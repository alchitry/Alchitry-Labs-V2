use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    fs,
    future::Future,
    hash::Hash,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use gpui_kit::{
    App, Asset, AssetLogger, Bounds, DevicePixels, Div, ObjectFit, ParentElement, Pixels,
    RenderImage, SharedString, Size, Styled, SvgSize, Window, canvas, div,
};

const MAX_RASTER_SIZE: f32 = 8192.0;
const RASTER_CACHE_CAPACITY: usize = 32;
const RESIZE_RASTER_DEBOUNCE: Duration = Duration::from_millis(120);

/// Identifies SVG content from an embedded asset, filesystem path, or in-memory bytes.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum SvgSource {
    /// An asset path resolved by the application's configured asset source.
    Embedded(SharedString),
    /// An SVG loaded from a filesystem path.
    File(Arc<Path>),
    /// SVG bytes owned by the caller.
    Bytes(Arc<[u8]>),
}

impl SvgSource {
    /// Creates an SVG source backed by a filesystem path.
    pub fn file(path: impl Into<PathBuf>) -> Self {
        Self::File(path.into().into())
    }

    /// Creates an SVG source backed by in-memory bytes.
    pub fn bytes(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self::Bytes(bytes.into())
    }
}

impl From<&'static str> for SvgSource {
    fn from(path: &'static str) -> Self {
        Self::Embedded(path.into())
    }
}

impl From<String> for SvgSource {
    fn from(path: String) -> Self {
        Self::Embedded(path.into())
    }
}

impl From<SharedString> for SvgSource {
    fn from(path: SharedString) -> Self {
        Self::Embedded(path)
    }
}

impl From<PathBuf> for SvgSource {
    fn from(path: PathBuf) -> Self {
        Self::File(path.into())
    }
}

impl From<Arc<Path>> for SvgSource {
    fn from(path: Arc<Path>) -> Self {
        Self::File(path)
    }
}

impl From<Arc<[u8]>> for SvgSource {
    fn from(bytes: Arc<[u8]>) -> Self {
        Self::Bytes(bytes)
    }
}

impl From<&'static [u8]> for SvgSource {
    fn from(bytes: &'static [u8]) -> Self {
        Self::Bytes(Arc::from(bytes))
    }
}

/// Creates an SVG image that is rasterized at its displayed device-pixel size.
///
/// The returned element defaults to `ObjectFit::Contain` and can be styled like a `Div`.
pub fn svg_image(source: impl Into<SvgSource>) -> Div {
    svg_image_with_fit(source, ObjectFit::Contain)
}

/// Creates an SVG image with an explicit object-fit mode.
pub fn svg_image_with_fit(source: impl Into<SvgSource>, object_fit: ObjectFit) -> Div {
    svg_image_with_options(source, object_fit, false)
}

/// Creates an SVG image with explicit fitting and grayscale options.
pub fn svg_image_with_options(
    source: impl Into<SvgSource>,
    object_fit: ObjectFit,
    grayscale: bool,
) -> Div {
    let source = source.into();
    div().child(
        canvas(
            move |bounds, window, cx| {
                let Some(Ok(svg)) = window.use_asset::<AssetLogger<SvgLoader>>(&source, cx) else {
                    return None;
                };

                let image_bounds = object_fit.get_bounds(bounds, svg.natural_size);
                let raster_size = device_size(image_bounds.size, window.scale_factor());
                let key = RasterKey {
                    source: source.clone(),
                    size: DeviceSize::from(raster_size),
                };

                let cached = RASTER_CACHE
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .get(&key);
                let image = match cached {
                    Some(image) => image,
                    None => {
                        let image = cx
                            .svg_renderer()
                            .render_parsed(&svg.parsed, SvgSize::ExactSize(raster_size))
                            .ok()?;
                        let evicted = RASTER_CACHE
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .insert(key, image.clone());
                        drop(evicted);
                        image
                    }
                };

                Some((image_bounds, image))
            },
            move |bounds, image, window, _| {
                let Some((image_bounds, image)) = image else {
                    return;
                };
                let _ = window.paint_image(
                    bounds,
                    image_bounds,
                    Default::default(),
                    image,
                    0,
                    grayscale,
                );
            },
        )
        .size_full(),
    )
}

/// Reusable SVG layer optimized for large SVGs that are frequently rescaled.
///
/// While a window or pane is being resized, this paints the last rasterized GPU
/// texture stretched smoothly to the new bounds at zero CPU cost. Once resizing
/// settles (after a short debounce), it re-rasterizes the parsed SVG at the exact
/// target device-pixel size on a background thread and swaps in the crisp texture,
/// freeing the superseded GPU image.
#[derive(Clone)]
pub struct ScalableSvgLayer {
    inner: Rc<RefCell<ScalableSvgInner>>,
}

struct ScalableSvgInner {
    source: SvgSource,
    loaded: Option<Arc<LoadedSvg>>,
    current: Option<(DeviceSize, Arc<RenderImage>)>,
    pending_size: Option<DeviceSize>,
    generation: u64,
    stale_images: Vec<Arc<RenderImage>>,
}

impl ScalableSvgLayer {
    pub fn new(source: impl Into<SvgSource>) -> Self {
        Self {
            inner: Rc::new(RefCell::new(ScalableSvgInner {
                source: source.into(),
                loaded: None,
                current: None,
                pending_size: None,
                generation: 0,
                stale_images: Vec::new(),
            })),
        }
    }

    pub fn set_source(&self, source: impl Into<SvgSource>) {
        let source = source.into();
        let mut inner = self.inner.borrow_mut();
        if inner.source == source {
            return;
        }
        inner.source = source;
        inner.loaded = None;
        if let Some((_, old)) = inner.current.take() {
            inner.stale_images.push(old);
        }
        inner.pending_size = None;
        inner.generation = inner.generation.wrapping_add(1);
    }

    pub fn source(&self) -> SvgSource {
        self.inner.borrow().source.clone()
    }

    /// Drops any superseded GPU textures held by this layer.
    pub fn release_stale_images(&self, window: &mut Window) {
        let stale = std::mem::take(&mut self.inner.borrow_mut().stale_images);
        for image in stale {
            let _ = window.drop_image(image);
        }
    }

    /// Paints the SVG fitted into `image_bounds`, scheduling background
    /// re-rasterization when the target device-pixel size changes.
    pub fn paint(
        &self,
        clip_bounds: Bounds<Pixels>,
        image_bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.release_stale_images(window);

        if f32::from(image_bounds.size.width) <= 0.5 || f32::from(image_bounds.size.height) <= 0.5 {
            return;
        }

        let svg = {
            let cached = self.inner.borrow().loaded.clone();
            match cached {
                Some(svg) => svg,
                None => {
                    let source = self.inner.borrow().source.clone();
                    let Some(Ok(svg)) = window.use_asset::<AssetLogger<SvgLoader>>(&source, cx)
                    else {
                        return;
                    };
                    self.inner.borrow_mut().loaded = Some(svg.clone());
                    svg
                }
            }
        };

        let target_dev_size = device_size(image_bounds.size, window.scale_factor());
        let target_key = DeviceSize::from(target_dev_size);

        let current_image = {
            let mut inner = self.inner.borrow_mut();
            let needs_raster = match &inner.current {
                None => true,
                Some((cur, _)) => {
                    cur.width.abs_diff(target_key.width) > 1
                        || cur.height.abs_diff(target_key.height) > 1
                }
            };

            if !needs_raster {
                if inner.pending_size.is_some() {
                    inner.pending_size = None;
                    inner.generation = inner.generation.wrapping_add(1);
                }
            } else if inner.pending_size != Some(target_key) {
                inner.generation = inner.generation.wrapping_add(1);
                let generation = inner.generation;
                inner.pending_size = Some(target_key);
                let debounce = if inner.current.is_none() {
                    Duration::ZERO
                } else {
                    RESIZE_RASTER_DEBOUNCE
                };
                let weak_inner = Rc::downgrade(&self.inner);
                let svg_renderer = cx.svg_renderer();
                let window_handle = window.window_handle();
                let svg = svg.clone();

                cx.spawn(async move |cx| {
                    if !debounce.is_zero() {
                        cx.background_executor().timer(debounce).await;
                    }
                    let Some(inner_rc) = weak_inner.upgrade() else {
                        return;
                    };
                    if inner_rc.borrow().generation != generation {
                        return;
                    }

                    let rendered = cx
                        .background_executor()
                        .spawn(async move {
                            svg_renderer
                                .render_parsed(&svg.parsed, SvgSize::ExactSize(target_dev_size))
                                .ok()
                        })
                        .await;

                    let Some(inner_rc) = weak_inner.upgrade() else {
                        return;
                    };
                    let mut should_refresh = false;
                    {
                        let mut state = inner_rc.borrow_mut();
                        if state.pending_size == Some(target_key) {
                            state.pending_size = None;
                        }
                        if let Some(image) = rendered {
                            if state.generation == generation || state.current.is_none() {
                                if let Some((_, old)) =
                                    state.current.replace((target_key, image))
                                {
                                    state.stale_images.push(old);
                                }
                                should_refresh = true;
                            } else {
                                state.stale_images.push(image);
                            }
                        }
                    }
                    if should_refresh {
                        let _ = window_handle.update(cx, |_, window, _| window.refresh());
                    }
                })
                .detach();
            }

            inner.current.as_ref().map(|(_, image)| image.clone())
        };

        if let Some(image) = current_image {
            let _ = window.paint_image(
                clip_bounds,
                image_bounds,
                Default::default(),
                image,
                0,
                false,
            );
        }
    }

    #[cfg(test)]
    pub(crate) fn current_device_size(&self) -> Option<(u32, u32)> {
        self.inner
            .borrow()
            .current
            .as_ref()
            .map(|(size, _)| (size.width, size.height))
    }

    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.inner.borrow().generation
    }
}

#[derive(Clone)]
struct SvgLoader;

struct LoadedSvg {
    parsed: gpui_kit::ParsedSvg,
    natural_size: Size<DevicePixels>,
}

impl Asset for SvgLoader {
    type Source = SvgSource;
    type Output = Result<Arc<LoadedSvg>, SharedString>;

    fn load(
        source: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let asset_source = cx.asset_source().clone();
        let svg_renderer = cx.svg_renderer();
        async move {
            let bytes = match source {
                SvgSource::Embedded(path) => asset_source
                    .load(path.as_ref())
                    .map_err(|error| SharedString::from(error.to_string()))?
                    .or_else(|| {
                        crate::theme::embedded_asset_bytes(path.as_ref())
                            .map(std::borrow::Cow::Borrowed)
                    })
                    .ok_or_else(|| SharedString::from(format!("SVG asset not found: {path}")))?
                    .into_owned(),
                SvgSource::File(path) => fs::read(path.as_ref()).map_err(|error| {
                    SharedString::from(format!("Could not read {path:?}: {error}"))
                })?,
                SvgSource::Bytes(bytes) => bytes.to_vec(),
            };

            let tree = usvg::Tree::from_data(
                &bytes,
                &usvg::Options::default(),
                &usvg::Resolvers::default(),
            )
            .map_err(|error| SharedString::from(format!("Could not parse SVG: {error}")))?;
            let size = tree.size();
            let natural_size = Size::new(
                DevicePixels(size.width().round().max(1.0) as i32),
                DevicePixels(size.height().round().max(1.0) as i32),
            );
            let parsed = svg_renderer
                .parse_svg(&bytes)
                .map_err(|error| SharedString::from(format!("Could not parse SVG: {error}")))?;

            Ok(Arc::new(LoadedSvg {
                parsed,
                natural_size,
            }))
        }
    }
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct RasterKey {
    source: SvgSource,
    size: DeviceSize,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct DeviceSize {
    width: u32,
    height: u32,
}

impl From<Size<DevicePixels>> for DeviceSize {
    fn from(size: Size<DevicePixels>) -> Self {
        Self {
            width: u32::from(size.width),
            height: u32::from(size.height),
        }
    }
}

static RASTER_CACHE: LazyLock<Mutex<LruCache<RasterKey, Arc<RenderImage>>>> =
    LazyLock::new(|| Mutex::new(LruCache::new(RASTER_CACHE_CAPACITY)));

fn device_size(size: Size<Pixels>, scale_factor: f32) -> Size<DevicePixels> {
    let width = (f32::from(size.width) * scale_factor).max(1.0);
    let height = (f32::from(size.height) * scale_factor).max(1.0);
    let scale = (MAX_RASTER_SIZE / width)
        .min(MAX_RASTER_SIZE / height)
        .min(1.0);

    Size::new(
        DevicePixels((width * scale).round().clamp(1.0, MAX_RASTER_SIZE) as i32),
        DevicePixels((height * scale).round().clamp(1.0, MAX_RASTER_SIZE) as i32),
    )
}

struct LruCache<K, V> {
    capacity: usize,
    values: HashMap<K, V>,
    order: VecDeque<K>,
}

impl<K, V> LruCache<K, V>
where
    K: Clone + Eq + Hash,
{
    fn new(capacity: usize) -> Self {
        Self {
            capacity,
            values: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&mut self, key: &K) -> Option<V>
    where
        V: Clone,
    {
        let value = self.values.get(key)?.clone();
        self.order.retain(|entry| entry != key);
        self.order.push_back(key.clone());
        Some(value)
    }

    fn insert(&mut self, key: K, value: V) -> Vec<V> {
        self.order.retain(|entry| entry != &key);
        self.order.push_back(key.clone());
        let mut evicted = self
            .values
            .insert(key, value)
            .into_iter()
            .collect::<Vec<_>>();
        while self.values.len() > self.capacity {
            if let Some(oldest) = self.order.pop_front()
                && let Some(value) = self.values.remove(&oldest)
            {
                evicted.push(value);
            }
        }
        evicted
    }
}

#[cfg(test)]
pub(crate) fn raster_cache_contains(source: &SvgSource, size: Size<DevicePixels>) -> bool {
    RASTER_CACHE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .values
        .contains_key(&RasterKey {
            source: source.clone(),
            size: DeviceSize::from(size),
        })
}

#[cfg(test)]
pub(crate) fn device_size_for_test(size: Size<Pixels>, scale_factor: f32) -> Size<DevicePixels> {
    device_size(size, scale_factor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui_kit::{AssetSource, Bounds, SvgRenderer, assets::Assets, point, px, size};

    #[test]
    fn object_fit_modes_calculate_expected_bounds() {
        let bounds = Bounds {
            origin: point(px(10.), px(20.)),
            size: size(px(100.), px(50.)),
        };
        let natural = size(DevicePixels(100), DevicePixels(100));

        let contain = ObjectFit::Contain.get_bounds(bounds, natural);
        assert_eq!(contain.origin, point(px(35.), px(20.)));
        assert_eq!(contain.size, size(px(50.), px(50.)));

        let cover = ObjectFit::Cover.get_bounds(bounds, natural);
        assert_eq!(cover.origin, point(px(10.), px(-5.)));
        assert_eq!(cover.size, size(px(100.), px(100.)));

        let fill = ObjectFit::Fill.get_bounds(bounds, natural);
        assert_eq!(fill, bounds);

        let scale_down = ObjectFit::ScaleDown.get_bounds(bounds, natural);
        assert_eq!(scale_down, contain);

        let none = ObjectFit::None.get_bounds(bounds, natural);
        assert_eq!(none.size, size(px(100.), px(100.)));
    }

    #[test]
    fn device_size_tracks_scale_and_caps_large_rasters() {
        let logical_size = size(px(20.), px(10.));
        assert_eq!(
            device_size(logical_size, 1.0),
            size(DevicePixels(20), DevicePixels(10))
        );
        assert_eq!(
            device_size(logical_size, 1.5),
            size(DevicePixels(30), DevicePixels(15))
        );
        assert_eq!(
            device_size(logical_size, 2.0),
            size(DevicePixels(40), DevicePixels(20))
        );
        assert_eq!(
            device_size(size(px(20_000.), px(10_000.)), 1.0),
            size(DevicePixels(8192), DevicePixels(4096))
        );
    }

    #[test]
    fn raster_cache_reuses_size_keys_and_evicts_least_recently_used() {
        let mut cache = LruCache::new(2);
        assert!(cache.insert("first", 1).is_empty());
        assert!(cache.insert("second", 2).is_empty());
        assert_eq!(cache.get(&"first"), Some(1));
        assert!(cache.get(&"first").is_some());
        assert_eq!(cache.get(&"second"), Some(2));
        assert_eq!(cache.insert("third", 3), vec![1]);
        assert_eq!(cache.get(&"first"), None);

        let source = SvgSource::from("icon.svg");
        let small = RasterKey {
            source: source.clone(),
            size: DeviceSize {
                width: 20,
                height: 20,
            },
        };
        let large = RasterKey {
            source,
            size: DeviceSize {
                width: 40,
                height: 40,
            },
        };
        let mut cache = LruCache::new(2);
        cache.insert(small.clone(), 20);
        assert_eq!(cache.get(&small), Some(20));
        assert_eq!(cache.get(&large), None);
    }

    #[test]
    fn svg_renderer_produces_the_requested_device_pixel_dimensions() {
        let asset_source: Arc<dyn AssetSource> = Arc::new(Assets);
        let renderer = SvgRenderer::new(asset_source);
        let svg = renderer
            .parse_svg(br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="5"><rect width="10" height="5" fill="red"/></svg>"#)
            .unwrap();
        let image = renderer
            .render_parsed(
                &svg,
                SvgSize::ExactSize(size(DevicePixels(30), DevicePixels(15))),
            )
            .unwrap();
        assert_eq!(image.size(0), size(DevicePixels(30), DevicePixels(15)));
    }
}
