//! Bounded cover-art cache for the `img(PathBuf)` covers in the root view.
//!
//! Design:
//! - Key: `gpui::hash((Resource, side))`; `side` is 64 logical px times the
//!   window scale factor, clamped to 64..=128, so thumbnails match the 44 px slots.
//! - Shape: the covers use `ObjectFit::Cover`, so each source is center-cropped to
//!   its largest square and then scaled to exactly `side x side` (small art is
//!   upscaled). One fixed size per entry keeps quality equal to the old full-size
//!   decode and makes the byte cost exactly `side * side * 4 * 2`.
//! - Budget: 8 MiB of resident bytes, counting the decoded thumbnail plus the
//!   sprite-atlas copy the GPU keeps while the image is painted.
//! - Eviction: least-recently-used first; every evicted image goes through
//!   `App::drop_image`, so its atlas tile is released, not just the `Arc`.
//! - Failures: cached at zero cost (so a bad file is not retried every frame) but
//!   kept in a separate log capped at `MAX_FAILED`, evicting the oldest; errors
//!   therefore cannot grow with the library either.
//! - Decode: `ImageReader` with dimension/allocation limits plus a post-decode
//!   RGBA cap (32 MiB), on the background executor, at most `MAX_INFLIGHT` at a
//!   time; layout/paint only look at finished entries and never read from disk.
//!
//! The LRU/budget, failure bound, crop plan and decode limits are pure logic and
//! unit-tested below; the GPUI window/atlas wiring is exercised by the manual
//! smoke list in the report.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{
    App, AppContext as _, Entity, ImageCache, ImageCacheError, RenderImage, Resource, WeakEntity,
    Window, hash,
};

/// A cached thumbnail is resident twice: once as the decoded buffer kept in this
/// cache and once as the sprite-atlas texture.
const RESIDENT_COPIES: usize = 2;

/// Byte budget for both copies of every cached thumbnail.
const DEFAULT_BUDGET_BYTES: usize = 8 * 1024 * 1024;

/// Thumbnail target in logical pixels (the covers render in 44 px slots).
const TARGET_LOGICAL_SIDE: f32 = 64.0;

const MAX_SIDE: u32 = 128;
const MIN_SIDE: u32 = 64;

/// Decodes in flight at once; bounds the transient source-size decode buffers.
const MAX_INFLIGHT: usize = 2;

/// Refuse absurd source dimensions instead of trying to decode them.
const MAX_SOURCE_SIDE: u32 = 4096;

/// Decoder allocation ceiling, and hard cap for the RGBA copy that follows
/// (`width * height * 4`), so a low-bpp source cannot blow past it.
const MAX_DECODE_ALLOC: u64 = 32 * 1024 * 1024;

/// Failed decodes are cached (no per-frame retry), but this many at most.
const MAX_FAILED: usize = 128;

/// How long a capped request waits before asking the view to render again.
const RETRY_DELAY: Duration = Duration::from_millis(50);

pub(crate) struct CoverCache {
    entries: HashMap<u64, Entry>,
    lru: Lru,
    failures: FailureLog,
    inflight: usize,
    budget: usize,
    self_ref: WeakEntity<Self>,
    retry_scheduled: Arc<AtomicBool>,
}

enum Entry {
    /// A background task owns the decode; the finished image arrives via `finish`.
    Loading { side: u32 },
    /// Decoded image (or its error); a success is costed in `lru`, an error costs 0.
    Ready(Result<Arc<RenderImage>, ImageCacheError>),
}

impl CoverCache {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        let cache = cx.new(|cx| Self {
            entries: HashMap::new(),
            lru: Lru::default(),
            failures: FailureLog::default(),
            inflight: 0,
            budget: DEFAULT_BUDGET_BYTES,
            self_ref: cx.weak_entity(),
            retry_scheduled: Arc::new(AtomicBool::new(false)),
        });
        cx.observe_release(&cache, |cache, cx| {
            for (_, entry) in cache.entries.drain() {
                if let Entry::Ready(Ok(image)) = entry {
                    cx.drop_image(image, None);
                }
            }
        })
        .detach();
        cache
    }

    fn load_cover(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let side = thumbnail_side(window.scale_factor());
        let key = cover_key(resource, side);

        let cached = match self.entries.get(&key) {
            Some(Entry::Ready(result)) => Some(result.clone()),
            Some(Entry::Loading { .. }) | None => None,
        };
        if let Some(result) = cached {
            self.lru.touch(key);
            return Some(result);
        }
        if self.entries.contains_key(&key) {
            return None;
        }

        if self.inflight >= MAX_INFLIGHT {
            self.schedule_retry(window, cx);
            return None;
        }

        self.inflight += 1;
        self.entries.insert(key, Entry::Loading { side });

        let this = self.self_ref.clone();
        let view = window.current_view();
        let source = resource.clone();
        let decode = cx
            .background_executor()
            .spawn(async move { decode_thumbnail(&source, side) });

        window
            .spawn(cx, async move |cx| {
                let result = decode.await;
                let updated = cx
                    .update(move |window, cx| {
                        this.update(cx, |cache, cache_cx| {
                            cache.finish(key, result, window, cache_cx)
                        })
                        .is_ok()
                    })
                    .unwrap_or(false);
                if updated {
                    cx.on_next_frame(move |_, cx| cx.notify(view));
                }
            })
            .detach();

        None
    }

    fn finish(
        &mut self,
        key: u64,
        result: Result<Arc<RenderImage>, ImageCacheError>,
        window: &mut Window,
        cx: &mut App,
    ) {
        for image in self.record_result(key, result) {
            cx.drop_image(image, Some(window));
        }
    }

    /// Applies a finished decode to the tables. Returns the images evicted by the
    /// byte budget so the caller can release their atlas tiles.
    fn record_result(
        &mut self,
        key: u64,
        result: Result<Arc<RenderImage>, ImageCacheError>,
    ) -> Vec<Arc<RenderImage>> {
        self.inflight = self.inflight.saturating_sub(1);

        let side = match self.entries.get(&key) {
            Some(Entry::Loading { side }) => *side,
            _ => return Vec::new(),
        };

        let failed = result.is_err();
        self.entries.insert(key, Entry::Ready(result));
        if failed {
            // Errors cost no budget; the dedicated failure log bounds them.
            self.lru.insert(key, 0);
            evict_displaced_failure(&mut self.entries, &mut self.lru, &mut self.failures, key);
        } else {
            self.failures.forget(key);
            self.lru.insert(key, image_cost(side));
        }

        let mut released = Vec::new();
        for evicted in self.lru.evict_to_fit(self.budget) {
            match self.entries.remove(&evicted) {
                Some(Entry::Ready(Ok(image))) => released.push(image),
                Some(Entry::Ready(Err(_))) => self.failures.forget(evicted),
                Some(Entry::Loading { .. }) | None => {}
            }
        }
        released
    }

    /// A capped miss is not inserted; ask for another frame so the visible
    /// images retry once a slot frees up.
    fn schedule_retry(&self, window: &mut Window, cx: &mut App) {
        if self.retry_scheduled.swap(true, Ordering::Relaxed) {
            return;
        }
        let flag = Arc::clone(&self.retry_scheduled);
        let view = window.current_view();
        window
            .spawn(cx, async move |cx| {
                cx.background_executor().timer(RETRY_DELAY).await;
                flag.store(false, Ordering::Relaxed);
                cx.on_next_frame(move |_, cx| cx.notify(view));
            })
            .detach();
    }
}

impl ImageCache for CoverCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        self.load_cover(resource, window, cx)
    }
}

fn cover_key(resource: &Resource, side: u32) -> u64 {
    hash(&(resource, side))
}

/// Side length of the decoded thumbnail for the current display scale.
fn thumbnail_side(scale_factor: f32) -> u32 {
    let scaled = TARGET_LOGICAL_SIDE * scale_factor;
    (scaled.round() as u32).clamp(MIN_SIDE, MAX_SIDE)
}

/// Fixed resident cost of one thumbnail at `side`, for the decoded buffer plus
/// its sprite-atlas copy.
fn image_cost(side: u32) -> usize {
    let side = side as usize;
    side * side * 4 * RESIDENT_COPIES
}

/// Where to crop and how large the resulting square thumbnail is.
#[derive(Debug, PartialEq, Eq)]
struct ThumbnailPlan {
    left: u32,
    top: u32,
    /// Side of the centered source square.
    crop_side: u32,
    /// Side of the square written out (cover art is always scaled to this).
    output_side: u32,
}

/// Center-crops to the largest square, matching `ObjectFit::Cover`, then scales
/// to `output_side` square (up or down).
///
/// Dimensions must be non-zero: `decode_thumbnail` rejects zero-sized decodes
/// before planning, because `imageops::crop(..., 1, 1)` on an empty buffer would
/// panic in the decoder helper.
fn thumbnail_plan(width: u32, height: u32, output_side: u32) -> ThumbnailPlan {
    debug_assert!(
        width > 0 && height > 0,
        "zero-sized covers are rejected before planning"
    );
    let crop_side = width.min(height);
    ThumbnailPlan {
        left: width.saturating_sub(crop_side) / 2,
        top: height.saturating_sub(crop_side) / 2,
        crop_side,
        output_side,
    }
}

/// Decoder limits: reject huge dimensions and cap decoder allocations. Covers
/// in the cache are 500x500; anything past these limits falls back to the icon.
/// These only bound the decoder's own buffers, so `decode_thumbnail` checks the
/// RGBA copy separately after decoding.
fn decode_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SOURCE_SIDE);
    limits.max_image_height = Some(MAX_SOURCE_SIDE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    limits
}

fn decode_thumbnail(resource: &Resource, side: u32) -> Result<Arc<RenderImage>, ImageCacheError> {
    let Resource::Path(path) = resource else {
        return Err(ImageCacheError::Asset(
            "cover cache only loads file paths".into(),
        ));
    };

    let file = std::fs::File::open(path.as_ref())?;
    let mut reader = image::ImageReader::new(std::io::BufReader::new(file));
    reader = reader.with_guessed_format()?;
    reader.limits(decode_limits());
    let decoded = reader
        .decode()
        .map_err(|error| ImageCacheError::Image(Arc::new(error)))?;

    // `Limits::max_alloc` mostly bounds the decoder's own buffers; a low-bpp
    // source can still fit there and blow up in the RGBA copy below. Cap that
    // copy explicitly so the per-decode peak stays bounded (≈2896x2896 max).
    let rgba_bytes = (decoded.width() as u64)
        .checked_mul(decoded.height() as u64)
        .and_then(|pixels| pixels.checked_mul(4));
    match rgba_bytes {
        Some(bytes) if bytes <= MAX_DECODE_ALLOC => {}
        _ => {
            return Err(ImageCacheError::Asset(
                "cover source exceeds the RGBA decode budget".into(),
            ));
        }
    }

    let mut rgba = decoded.into_rgba8();
    if rgba.width() == 0 || rgba.height() == 0 {
        return Err(ImageCacheError::Asset(
            "cover decoded with zero dimensions".into(),
        ));
    }
    let plan = thumbnail_plan(rgba.width(), rgba.height(), side);
    // In-place crop view: no second full-size RGBA copy next to `rgba`.
    let cropped = image::imageops::crop(
        &mut rgba,
        plan.left,
        plan.top,
        plan.crop_side,
        plan.crop_side,
    );
    let mut frame = image::Frame::new(image::imageops::resize(
        &*cropped,
        plan.output_side,
        plan.output_side,
        image::imageops::FilterType::Triangle,
    ));

    // `ImageAssetLoader` hands BGRA to the sprite atlas; match it exactly.
    for pixel in frame.buffer_mut().chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }

    Ok(Arc::new(RenderImage::new(vec![frame])))
}

/// Recency log for cached failures. Successes are not tracked here; the byte LRU
/// already bounds them.
struct FailureLog {
    limit: usize,
    order: VecDeque<u64>,
}

impl FailureLog {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            order: VecDeque::new(),
        }
    }

    /// Records `key` and returns the oldest key displaced by the limit, if any.
    fn record(&mut self, key: u64) -> Option<u64> {
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
        self.order.push_back(key);
        if self.order.len() > self.limit {
            self.order.pop_front()
        } else {
            None
        }
    }

    fn forget(&mut self, key: u64) {
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
    }
}

impl Default for FailureLog {
    fn default() -> Self {
        Self::new(MAX_FAILED)
    }
}

/// Drops the failure displaced when the log is full, unless that key has since
/// been replaced by a loading or successful entry. Returns the evicted key.
fn evict_displaced_failure(
    entries: &mut HashMap<u64, Entry>,
    lru: &mut Lru,
    failures: &mut FailureLog,
    key: u64,
) -> Option<u64> {
    let displaced = failures.record(key)?;
    if matches!(entries.get(&displaced), Some(Entry::Ready(Err(_)))) {
        entries.remove(&displaced);
        lru.remove(displaced);
        Some(displaced)
    } else {
        None
    }
}

/// LRU bookkeeping: recency order plus per-entry cost and the running total.
#[derive(Default)]
struct Lru {
    /// Front is least recently used, back is most recently used.
    order: VecDeque<u64>,
    costs: HashMap<u64, usize>,
    used: usize,
}

impl Lru {
    fn touch(&mut self, key: u64) {
        if !self.costs.contains_key(&key) {
            return;
        }
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
        self.order.push_back(key);
    }

    fn insert(&mut self, key: u64, cost: usize) {
        if let Some(previous) = self.costs.insert(key, cost) {
            self.used = self.used.saturating_sub(previous);
        }
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
        self.used += cost;
        self.order.push_back(key);
    }

    fn remove(&mut self, key: u64) {
        if let Some(cost) = self.costs.remove(&key) {
            self.used = self.used.saturating_sub(cost);
        }
        if let Some(position) = self.order.iter().position(|candidate| *candidate == key) {
            self.order.remove(position);
        }
    }

    /// Pops least-recently-used keys until the budget fits. The most recent entry
    /// is always kept, so one oversized image cannot be dropped immediately after
    /// it finished decoding (overshoot stays bounded by a single thumbnail).
    fn evict_to_fit(&mut self, budget: usize) -> Vec<u64> {
        let mut evicted = Vec::new();
        while self.used > budget && self.order.len() > 1 {
            let Some(key) = self.order.pop_front() else {
                break;
            };
            let cost = self.costs.remove(&key).unwrap_or(0);
            self.used = self.used.saturating_sub(cost);
            evicted.push(key);
        }
        evicted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Temporary PNG removed on drop, including when an assertion panics.
    struct TempPng(std::path::PathBuf);

    impl TempPng {
        fn new(label: &str) -> Self {
            static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "kba-cover-cache-{}-{}-{label}.png",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            Self(path)
        }

        fn path(&self) -> &std::path::Path {
            &self.0
        }
    }

    impl Drop for TempPng {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn failure() -> Entry {
        Entry::Ready(Err(ImageCacheError::Asset("bad cover".into())))
    }

    #[test]
    fn budget_evicts_oldest_first() {
        let mut lru = Lru::default();
        lru.insert(1, 4);
        lru.insert(2, 4);
        lru.insert(3, 4);

        assert_eq!(lru.evict_to_fit(8), vec![1]);
        assert_eq!(lru.used, 8);
        assert_eq!(lru.evict_to_fit(4), vec![2]);
        assert_eq!(lru.used, 4);
        assert_eq!(lru.order.len(), 1);
    }

    #[test]
    fn touch_refreshes_recency() {
        let mut lru = Lru::default();
        lru.insert(1, 4);
        lru.insert(2, 4);

        lru.touch(1);
        assert_eq!(lru.evict_to_fit(4), vec![2]);
    }

    #[test]
    fn last_entry_survives_budget_overflow() {
        let mut lru = Lru::default();
        lru.insert(7, 64);

        assert!(lru.evict_to_fit(8).is_empty());
        assert_eq!(lru.used, 64);
    }

    #[test]
    fn reinsert_replaces_cost_and_order() {
        let mut lru = Lru::default();
        lru.insert(1, 4);
        lru.insert(2, 4);
        lru.insert(1, 6);

        assert_eq!(lru.used, 10);
        assert_eq!(lru.order.len(), 2);
        // 2 is now the oldest entry after 1 was reinserted.
        assert_eq!(lru.evict_to_fit(6), vec![2]);
    }

    #[test]
    fn zero_cost_failures_are_not_evicted_by_budget() {
        let mut lru = Lru::default();
        lru.insert(1, 0);
        lru.insert(2, 4);

        assert!(lru.evict_to_fit(8).is_empty());
        assert_eq!(lru.used, 4);
        assert_eq!(lru.order.len(), 2);
    }

    #[test]
    fn cover_plan_always_outputs_a_square_at_the_target_side() {
        for (width, height) in [(1000, 500), (500, 1000), (40, 20), (500, 500)] {
            let plan = thumbnail_plan(width, height, 64);
            assert_eq!((plan.output_side, plan.output_side), (64, 64));
            assert_eq!(plan.crop_side, width.min(height));
        }

        let wide = thumbnail_plan(1000, 500, 64);
        assert_eq!(
            wide,
            ThumbnailPlan {
                left: 250,
                top: 0,
                crop_side: 500,
                output_side: 64,
            }
        );

        let tall = thumbnail_plan(500, 1000, 64);
        assert_eq!(
            tall,
            ThumbnailPlan {
                left: 0,
                top: 250,
                crop_side: 500,
                output_side: 64,
            }
        );

        // Small art is upscaled to the target square instead of being letterboxed.
        let small = thumbnail_plan(40, 20, 64);
        assert_eq!(
            small,
            ThumbnailPlan {
                left: 10,
                top: 0,
                crop_side: 20,
                output_side: 64,
            }
        );
        assert_eq!((small.output_side, small.output_side), (64, 64));

        let square = thumbnail_plan(500, 500, 128);
        assert_eq!((square.left, square.top, square.crop_side), (0, 0, 500));
        assert_eq!(square.output_side, 128);
    }

    #[test]
    fn thumbnail_side_follows_scale_factor() {
        assert_eq!(thumbnail_side(1.0), 64);
        assert_eq!(thumbnail_side(1.25), 80);
        assert_eq!(thumbnail_side(1.5), 96);
        assert_eq!(thumbnail_side(2.0), 128);
        assert_eq!(thumbnail_side(3.0), 128);
    }

    #[test]
    fn thumbnail_cost_is_fixed_by_side() {
        assert_eq!(image_cost(64), 64 * 64 * 4 * 2);
        assert_eq!(image_cost(128), 128 * 128 * 4 * 2);
        assert_eq!(image_cost(128), 128 * 1024);
    }

    #[test]
    fn decode_limits_reject_oversized_sources_and_allocations() {
        let limits = decode_limits();
        assert_eq!(limits.max_image_width, Some(MAX_SOURCE_SIDE));
        assert_eq!(limits.max_image_height, Some(MAX_SOURCE_SIDE));
        assert_eq!(limits.max_alloc, Some(MAX_DECODE_ALLOC));

        assert!(limits.check_dimensions(500, 500).is_ok());
        assert!(
            limits
                .check_dimensions(MAX_SOURCE_SIDE, MAX_SOURCE_SIDE)
                .is_ok()
        );
        assert!(limits.check_dimensions(MAX_SOURCE_SIDE + 1, 500).is_err());
        assert!(limits.check_dimensions(500, MAX_SOURCE_SIDE + 1).is_err());
    }

    #[test]
    fn failure_log_evicts_oldest_past_its_limit() {
        let mut failures = FailureLog::new(2);
        assert_eq!(failures.record(1), None);
        assert_eq!(failures.record(2), None);
        assert_eq!(failures.record(3), Some(1));
        assert_eq!(failures.record(4), Some(2));
        assert_eq!(failures.order, VecDeque::from([3, 4]));

        // A repeated failure refreshes its position, matching LRU intent.
        assert_eq!(failures.record(3), None);
        assert_eq!(failures.order, VecDeque::from([4, 3]));
    }

    #[test]
    fn displaced_failure_is_removed_and_can_load_again() {
        let mut entries = HashMap::new();
        let mut lru = Lru::default();
        let mut failures = FailureLog::new(2);

        for key in 0..2 {
            entries.insert(key, failure());
            lru.insert(key, 0);
            assert_eq!(
                evict_displaced_failure(&mut entries, &mut lru, &mut failures, key),
                None
            );
        }

        entries.insert(2, failure());
        lru.insert(2, 0);
        assert_eq!(
            evict_displaced_failure(&mut entries, &mut lru, &mut failures, 2),
            Some(0)
        );
        assert!(!entries.contains_key(&0));
        assert_eq!(lru.used, 0);
        assert_eq!(lru.order.len(), 2);

        // The displaced path is free again, so a later request can start loading.
        entries.insert(0, Entry::Loading { side: 64 });
        assert!(matches!(entries.get(&0), Some(Entry::Loading { .. })));
    }

    #[test]
    fn key_separates_paths_and_sizes() {
        let first = cover_key(&Resource::from(std::path::PathBuf::from("a.jpg")), 64);
        let second = cover_key(&Resource::from(std::path::PathBuf::from("b.jpg")), 64);
        let scaled = cover_key(&Resource::from(std::path::PathBuf::from("a.jpg")), 128);
        assert_ne!(first, second);
        assert_ne!(first, scaled);
    }

    #[test]
    fn decode_thumbnail_writes_a_square_bgra_thumbnail() {
        let file = TempPng::new("red");
        image::RgbaImage::from_pixel(500, 500, image::Rgba([255, 0, 0, 255]))
            .save_with_format(file.path(), image::ImageFormat::Png)
            .unwrap();

        let cover = decode_thumbnail(&Resource::from(file.path().to_path_buf()), 64)
            .expect("500x500 png should decode");

        let size = cover.size(0);
        assert_eq!((size.width.0, size.height.0), (64, 64));

        let bytes = cover.as_bytes(0).expect("frame 0 exists");
        let offset = (32 * 64 + 32) * 4;
        assert_eq!(
            &bytes[offset..offset + 4],
            &[0, 0, 255, 255],
            "opaque red RGBA must become BGRA for the sprite atlas"
        );
    }

    #[test]
    fn decode_thumbnail_rejects_a_source_past_the_dimension_limit() {
        let file = TempPng::new("wide");
        image::RgbaImage::from_pixel(MAX_SOURCE_SIDE + 1, 1, image::Rgba([0, 0, 0, 255]))
            .save_with_format(file.path(), image::ImageFormat::Png)
            .unwrap();

        assert!(decode_thumbnail(&Resource::from(file.path().to_path_buf()), 64).is_err());
    }

    #[test]
    fn decode_thumbnail_rejects_a_source_whose_rgba_copy_exceeds_the_budget() {
        // Grayscale fits the decoder's 32 MiB allocation budget at 9.4 MB, but its
        // RGBA copy would be 37.7 MB; the post-decode guard must reject it.
        let file = TempPng::new("gray");
        image::GrayImage::from_pixel(4096, 2304, image::Luma([0]))
            .save_with_format(file.path(), image::ImageFormat::Png)
            .unwrap();

        let error = decode_thumbnail(&Resource::from(file.path().to_path_buf()), 64)
            .expect_err("RGBA copy over budget must be rejected");
        match error {
            ImageCacheError::Asset(message) => assert!(message.contains("RGBA")),
            other => panic!("expected the RGBA budget guard, got {other:?}"),
        }
    }
}
