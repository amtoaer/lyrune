use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::{Context as _, bail};
use directories::ProjectDirs;
use fast_image_resize::{FilterType, ResizeAlg, ResizeOptions, Resizer};
use futures_util::{AsyncReadExt as _, future::BoxFuture};
use gpui::http_client::{self, AsyncBody, HttpClient, Request, Response, Url};
use gpui::{
    App, AppContext as _, Asset, Context, Entity, Hsla, ImageCache, ImageCacheError,
    ImageCacheItem, ImageSource, Pixels, RenderImage, Resource, Task, Window, hash,
};
use lru::LruCache;
use lyrune_audio::cache_key;
use palette::{FromColor, IsWithinBounds, LinSrgb, Oklab, Srgb, convert::FromColorUnclamped};

use crate::runtime::RUNTIME;
use crate::settings::DEFAULT_LYRIC_GLOW_PERCENT;
use crate::singleflight::SingleFlight;

const IMAGE_CACHE_DIR: &str = "images-v1";
const THUMBNAIL_CACHE_DIR: &str = "thumbnails-v1";
const BLURRED_COVER_SIZE: u32 = 128;

#[derive(Clone)]
pub(crate) enum CachedImageFile {}

#[derive(Clone)]
enum CachedThumbnailFile {}

struct BlurredCoverImage {
    image: Option<Result<Arc<RenderImage>, ImageCacheError>>,
    _task: Task<()>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum CachedImageSize {
    Px64,
    Px128,
    Px256,
    Px512,
}

impl CachedImageSize {
    const ALL: [Self; 4] = [Self::Px64, Self::Px128, Self::Px256, Self::Px512];

    fn pixels(self) -> u32 {
        match self {
            Self::Px64 => 64,
            Self::Px128 => 128,
            Self::Px256 => 256,
            Self::Px512 => 512,
        }
    }

    fn for_display_size(size: Pixels, scale_factor: f32) -> Option<Self> {
        let physical_size = (f32::from(size) * scale_factor).ceil();
        if physical_size <= 64. {
            Some(Self::Px64)
        } else if physical_size <= 128. {
            Some(Self::Px128)
        } else if physical_size <= 256. {
            Some(Self::Px256)
        } else if physical_size <= 512. {
            Some(Self::Px512)
        } else {
            None
        }
    }

    fn resource_suffix(self) -> &'static str {
        match self {
            Self::Px64 => "#lyrune-thumbnail-v1-64",
            Self::Px128 => "#lyrune-thumbnail-v1-128",
            Self::Px256 => "#lyrune-thumbnail-v1-256",
            Self::Px512 => "#lyrune-thumbnail-v1-512",
        }
    }
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct ThumbnailSource {
    original: Arc<Path>,
    cache_key: String,
    size: CachedImageSize,
}

#[derive(Clone, Eq, Hash, PartialEq)]
struct BlurredCoverSource {
    path: Arc<Path>,
    style: BlurredCoverStyle,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
pub(crate) struct BlurredCoverStyle {
    pub background: Hsla,
    pub glow_percent: u32,
    pub blur_percent: u32,
}

pub struct CachedImageCache {
    items: LruCache<u64, Entity<ImageCacheItem>>,
}

impl Asset for CachedImageFile {
    type Source = String;
    type Output = Result<Arc<Path>, ImageCacheError>;

    fn load(
        url: Self::Source,
        cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        let client = cx.http_client();
        async move {
            RUNTIME
                .spawn(cache_image_file(client, url))
                .await
                .context("等待图片缓存任务失败")?
                .map(Arc::from)
                .map_err(ImageCacheError::from)
        }
    }
}

#[allow(clippy::manual_async_fn)]
impl Asset for CachedThumbnailFile {
    type Source = ThumbnailSource;
    type Output = Result<Arc<Path>, ImageCacheError>;

    fn load(
        source: Self::Source,
        _cx: &mut App,
    ) -> impl Future<Output = Self::Output> + Send + 'static {
        async move {
            RUNTIME
                .spawn_blocking(move || cache_thumbnail_file(source))
                .await
                .context("等待缩略图缓存任务失败")?
                .map(Arc::from)
                .map_err(ImageCacheError::from)
        }
    }
}

impl CachedImageCache {
    pub(crate) fn cover(
        &mut self,
        url: &str,
        size: Pixels,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let ImageSource::Resource(resource) =
            cached_image_source(url.to_owned(), size, window.scale_factor())
        else {
            unreachable!();
        };
        self.load(&resource, window, cx)
    }

    pub fn new(capacity: usize, cx: &mut App) -> Entity<Self> {
        let capacity = NonZeroUsize::new(capacity).unwrap_or(NonZeroUsize::MIN);
        cx.new(|_| Self {
            items: LruCache::new(capacity),
        })
    }

    pub fn set_capacity(&mut self, capacity: usize) {
        let capacity = NonZeroUsize::new(capacity).unwrap_or(NonZeroUsize::MIN);
        self.items.resize(capacity);
    }

    fn load_item(
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Entity<ImageCacheItem>, ImageCacheError>> {
        let source = match resource {
            Resource::Uri(uri) => {
                let (url, thumbnail_size) = split_thumbnail_resource(&uri.to_string());
                let path = match window.use_asset::<CachedImageFile>(&url, cx)? {
                    Ok(path) => path,
                    Err(error) => return Some(Err(error)),
                };
                let path = if let Some(size) = thumbnail_size {
                    let source = ThumbnailSource {
                        original: path.clone(),
                        cache_key: image_cache_key(&url),
                        size,
                    };
                    match window.use_asset::<CachedThumbnailFile>(&source, cx)? {
                        Ok(thumbnail) => thumbnail,
                        Err(_) => path,
                    }
                } else {
                    path
                };
                Resource::Path(path)
            }
            _ => resource.clone(),
        };
        let item = cx.new(|cx| ImageCacheItem::new(&source, cx));
        cx.observe_release(&item, |item, cx| {
            if let Some(Ok(image)) = item.get() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        Some(Ok(item))
    }
}

impl ImageCache for CachedImageCache {
    fn load(
        &mut self,
        resource: &Resource,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
        let key = hash(resource);
        // cached 视图重放绘制指令时不访问 LRU，但会保留 element state。
        // 让视图与 LRU 共同持有图片，最后一个引用释放后才能回收 GPU 区域。
        window.with_global_id(("cached-image", key).into(), |id, window| {
            window.with_element_state(
                id,
                |retained: Option<Option<Entity<ImageCacheItem>>>, window| {
                    let item = self.items.get(&key).cloned().or_else(|| retained.flatten());
                    let item = match item
                        .map(Ok)
                        .or_else(|| Self::load_item(resource, window, cx))
                    {
                        Some(Ok(item)) => item,
                        Some(Err(error)) => return (Some(Err(error)), None),
                        None => return (None, None),
                    };
                    if !self.items.contains(&key) {
                        self.items.put(key, item.clone());
                    }
                    let image = item.read(cx).use_image(window);
                    (image, Some(item))
                },
            )
        })
    }
}

impl BlurredCoverImage {
    fn new(source: BlurredCoverSource, cx: &mut Context<Self>) -> Self {
        let task = cx
            .background_executor()
            .spawn(async move { generate_blurred_cover(&source.path, source.style) });
        let task = cx.spawn(async move |this, cx| {
            let image = task.await.map_err(ImageCacheError::from);
            let _ = this.update(cx, |this, cx| {
                this.image = Some(image);
                cx.notify();
            });
        });
        cx.on_release(|this, cx| {
            if let Some(Ok(cover)) = this.image.take() {
                cx.drop_image(cover, None);
            }
        })
        .detach();
        Self {
            image: None,
            _task: task,
        }
    }
}

pub fn cached_image_source(url: String, size: Pixels, scale_factor: f32) -> ImageSource {
    match CachedImageSize::for_display_size(size, scale_factor) {
        Some(size) => ImageSource::Resource(Resource::Uri(
            format!("{url}{}", size.resource_suffix()).into(),
        )),
        None => url.into(),
    }
}

pub(crate) fn blurred_cover_image(
    url: &str,
    style: BlurredCoverStyle,
    window: &mut Window,
    cx: &mut App,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    let path = match window.use_asset::<CachedImageFile>(&url.to_owned(), cx)? {
        Ok(path) => path,
        Err(error) => return Some(Err(error)),
    };
    blurred_cover(BlurredCoverSource { path, style }, window, cx)
}

fn blurred_cover(
    source: BlurredCoverSource,
    window: &mut Window,
    cx: &mut App,
) -> Option<Result<Arc<RenderImage>, ImageCacheError>> {
    let image = window.use_keyed_state(("blurred-cover", hash(&source)), cx, |_, cx| {
        BlurredCoverImage::new(source, cx)
    });
    image.read(cx).image.clone()
}

fn generate_blurred_cover(
    path: &Path,
    style: BlurredCoverStyle,
) -> anyhow::Result<Arc<RenderImage>> {
    let image = image::ImageReader::open(path)
        .context("无法打开待模糊的封面")?
        .with_guessed_format()
        .context("无法识别封面格式")?
        .decode()
        .context("无法解码待模糊的封面")?;
    let cover = resize_cover(
        &image,
        BLURRED_COVER_SIZE,
        BLURRED_COVER_SIZE,
        &cover_options(),
    )?;
    let mut cover = cover.into_rgba32f();
    for pixel in cover.pixels_mut() {
        let alpha = pixel[3];
        if alpha < 1. {
            for channel in &mut pixel.0[..3] {
                *channel = *channel * alpha + (128. / 255.) * (1. - alpha);
            }
            pixel[3] = 1.;
        }
    }
    let sigma = BLURRED_COVER_SIZE as f32 * style.blur_percent as f32 / 100.;
    let blurred = image::imageops::blur(&cover, sigma);
    let background = apply_cover_tint(&blurred, style);
    Ok(Arc::new(RenderImage::new(smallvec::smallvec![
        image::Frame::new(background)
    ])))
}

fn apply_cover_tint(image: &image::Rgba32FImage, style: BlurredCoverStyle) -> image::RgbaImage {
    let bg = style.background.to_rgb();
    let base = Oklab::from_color(Srgb::new(bg.r, bg.g, bg.b));
    let colors: Vec<Oklab> = image
        .pixels()
        .map(|pixel| {
            let [r, g, b, _] = pixel.0;
            Oklab::from_color(Srgb::new(r, g, b))
        })
        .collect();
    let mean = colors.iter().map(|c| f64::from(c.l)).sum::<f64>() / colors.len() as f64;
    let strength = style.glow_percent as f32 / 100.;
    let default_strength = DEFAULT_LYRIC_GLOW_PERCENT as f32 / 100.;
    let boost = ((strength - default_strength).max(0.) / (1. - default_strength)).powi(2);
    let gain = 1. + 3. * boost;
    let detail_limit = 0.055 * (1. + boost);
    let chroma_limit = 0.082 * (1. + boost);
    let toward_mid = (0.5 - base.l) * 2.;
    let lightness_shift = toward_mid * 0.08 * (1. + boost);
    let outward_gain = 1. - boost * toward_mid.abs();
    let mut background = image::RgbaImage::new(image.width(), image.height());
    for (pixel, color) in background.pixels_mut().zip(colors) {
        let mut detail = ((color.l - mean as f32) * 0.24 * gain).clamp(-detail_limit, detail_limit);
        if detail * toward_mid < 0. {
            detail *= outward_gain;
        }
        let chroma = color.a.hypot(color.b);
        let chroma_gain = 0.68 * gain / (1. + 12. * boost * chroma);
        let scale = (chroma_limit / chroma.max(0.0001)).min(chroma_gain);
        let weight = ((chroma * scale - 0.002) / 0.08).clamp(0., 1.);
        let tint = Oklab::new(
            base.l + strength * (detail + lightness_shift * weight),
            base.a + strength * color.a * scale,
            base.b + strength * color.b * scale,
        );
        let rgb = Srgb::<u8>::from_linear(oklab_to_linear_srgb(tint));
        pixel.0 = [rgb.blue, rgb.green, rgb.red, 255];
    }
    background
}

fn oklab_to_linear_srgb(color: Oklab) -> LinSrgb {
    let mut rgb = LinSrgb::from_color_unclamped(color);
    if !rgb.is_within_bounds() {
        // 沿同一色相降低彩度进入 sRGB 色域，直接截断 RGB 会改变色相。
        let mut lower = 0.;
        let mut upper = 1.;
        rgb = LinSrgb::from_color_unclamped(Oklab::new(color.l, 0., 0.));
        for _ in 0..12 {
            let chroma = (lower + upper) / 2.;
            let candidate = LinSrgb::from_color_unclamped(Oklab::new(
                color.l,
                color.a * chroma,
                color.b * chroma,
            ));
            if candidate.is_within_bounds() {
                lower = chroma;
                rgb = candidate;
            } else {
                upper = chroma;
            }
        }
    }
    rgb
}

fn resize_cover(
    image: &image::DynamicImage,
    width: u32,
    height: u32,
    options: &ResizeOptions,
) -> anyhow::Result<image::DynamicImage> {
    let mut target = image::DynamicImage::new(width, height, image.color());
    Resizer::new().resize(image, &mut target, options)?;
    Ok(target)
}

fn cover_options() -> ResizeOptions {
    ResizeOptions::default()
        .fit_into_destination(None)
        .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
        .use_alpha(false)
}

pub(crate) async fn cache_image_file(
    client: Arc<dyn HttpClient>,
    url: String,
) -> anyhow::Result<PathBuf> {
    static DOWNLOADS: LazyLock<SingleFlight<String, PathBuf>> = LazyLock::new(Default::default);
    let root = image_cache_root()?;
    let key = url.clone();
    DOWNLOADS
        .run(url, false, move || {
            let root = root.clone();
            async move { cache_image_file_at(&root, client, key).await }
        })
        .await
}

fn image_cache_root() -> anyhow::Result<PathBuf> {
    Ok(ProjectDirs::from("dev", "lyrune", "Lyrune")
        .context("无法确定 Lyrune 图片缓存目录")?
        .cache_dir()
        .join(IMAGE_CACHE_DIR))
}

pub(crate) fn cached_image_url(url: &str) -> Option<String> {
    let root = image_cache_root().ok()?;
    cached_image_url_at(&root, url)
}

fn cached_image_url_at(root: &Path, url: &str) -> Option<String> {
    let path = root.join(image_cache_key(url));
    if !is_nonempty_file_sync(&path) {
        return None;
    }
    Url::from_file_path(path).ok().map(Into::into)
}

fn cache_thumbnail_file(source: ThumbnailSource) -> anyhow::Result<PathBuf> {
    let root = image_cache_root()?;
    cache_thumbnail_file_at(&root, source)
}

fn cache_thumbnail_file_at(root: &Path, source: ThumbnailSource) -> anyhow::Result<PathBuf> {
    let target_size = source.size.pixels();
    let root = root.join(THUMBNAIL_CACHE_DIR).join(target_size.to_string());
    let path = root.join(&source.cache_key);
    if is_nonempty_file_sync(&path) {
        return Ok(path);
    }

    let (width, height) = image::ImageReader::open(source.original.as_ref())
        .context("无法打开待缩放图片")?
        .with_guessed_format()
        .context("无法识别待缩放图片格式")?
        .into_dimensions()
        .context("无法读取待缩放图片的尺寸")?;
    if width <= target_size && height <= target_size {
        return Ok(source.original.to_path_buf());
    }

    std::fs::create_dir_all(&root).context("无法创建缩略图缓存目录")?;
    if is_nonempty_file_sync(&path) {
        return Ok(path);
    }

    let image = image::ImageReader::open(source.original.as_ref())
        .context("无法打开待缩放图片")?
        .with_guessed_format()
        .context("无法识别待缩放图片格式")?
        .decode()
        .context("无法解码待缩放图片")?;
    let ratio =
        (f64::from(target_size) / f64::from(width)).min(f64::from(target_size) / f64::from(height));
    let fitted_width = ((f64::from(width) * ratio).round() as u32).max(1);
    let fitted_height = ((f64::from(height) * ratio).round() as u32).max(1);
    let options = ResizeOptions::default()
        .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
        .use_alpha(false);
    let image = resize_cover(&image, fitted_width, fitted_height, &options)?;
    let temporary = root.join(format!(".{}.{}.tmp", source.cache_key, std::process::id()));
    image
        .save_with_format(&temporary, image::ImageFormat::Png)
        .context("无法写入缩略图缓存临时文件")?;
    if let Err(error) = std::fs::rename(&temporary, &path) {
        if is_nonempty_file_sync(&path) {
            let _ = std::fs::remove_file(&temporary);
        } else {
            let _ = std::fs::remove_file(&temporary);
            return Err(error).context("无法提交缩略图缓存文件");
        }
    }
    Ok(path)
}

fn is_nonempty_file_sync(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn split_thumbnail_resource(resource: &str) -> (String, Option<CachedImageSize>) {
    for size in CachedImageSize::ALL {
        if let Some(url) = resource.strip_suffix(size.resource_suffix()) {
            return (url.to_owned(), Some(size));
        }
    }
    (resource.to_owned(), None)
}

async fn cache_image_file_at(
    root: &Path,
    client: Arc<dyn HttpClient>,
    url: String,
) -> anyhow::Result<PathBuf> {
    let path = root.join(image_cache_key(&url));
    if is_nonempty_file(&path).await {
        return Ok(path);
    }

    tokio::fs::create_dir_all(&root)
        .await
        .context("无法创建图片缓存目录")?;
    if is_nonempty_file(&path).await {
        return Ok(path);
    }

    let mut response = client
        .get(&url, AsyncBody::default(), true)
        .await
        .with_context(|| format!("下载图片失败：{url}"))?;
    if !response.status().is_success() {
        bail!("下载图片失败：{url} 返回 {}", response.status());
    }

    let mut bytes = Vec::new();
    response
        .body_mut()
        .read_to_end(&mut bytes)
        .await
        .with_context(|| format!("读取图片响应失败：{url}"))?;
    if bytes.is_empty() {
        bail!("下载图片失败：{url} 返回空文件");
    }

    let temporary = root.join(format!(
        ".{}.{}.tmp",
        image_cache_key(&url),
        std::process::id()
    ));
    tokio::fs::write(&temporary, bytes)
        .await
        .context("无法写入图片缓存临时文件")?;
    if let Err(error) = tokio::fs::rename(&temporary, &path).await {
        if is_nonempty_file(&path).await {
            let _ = tokio::fs::remove_file(&temporary).await;
        } else {
            let _ = tokio::fs::remove_file(&temporary).await;
            return Err(error).context("无法提交图片缓存文件");
        }
    }
    Ok(path)
}

async fn is_nonempty_file(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn image_cache_key(url: &str) -> String {
    cache_key(url.as_bytes())
}

pub struct QqImageHttpClient {
    client: reqwest::Client,
    user_agent: http_client::http::HeaderValue,
}

impl QqImageHttpClient {
    pub fn new() -> anyhow::Result<Self> {
        let user_agent = http_client::http::HeaderValue::from_static("Lyrune/0.1");
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::REFERER,
            reqwest::header::HeaderValue::from_static("https://y.qq.com/"),
        );
        let client = reqwest::Client::builder()
            .user_agent(user_agent.clone())
            .default_headers(headers)
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self { client, user_agent })
    }
}

impl HttpClient for QqImageHttpClient {
    fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
        Some(&self.user_agent)
    }

    fn proxy(&self) -> Option<&Url> {
        None
    }

    fn send(
        &self,
        request: Request<AsyncBody>,
    ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
        let client = self.client.clone();
        let request = RUNTIME.spawn(async move {
            let (parts, mut body) = request.into_parts();
            let mut body_bytes = Vec::new();
            body.read_to_end(&mut body_bytes).await?;

            let mut request = client
                .request(parts.method, parts.uri.to_string())
                .headers(parts.headers);
            if !body_bytes.is_empty() {
                request = request.body(body_bytes);
            }

            let response = request.send().await?;
            let status = response.status();
            let headers = response.headers().clone();
            let bytes = response.bytes().await?;
            let mut response = Response::builder().status(status);
            *response
                .headers_mut()
                .expect("response builder accepts headers before body") = headers;
            anyhow::Ok(response.body(AsyncBody::from(bytes))?)
        });
        Box::pin(async move { request.await? })
    }
}

pub fn client() -> anyhow::Result<Arc<dyn HttpClient>> {
    Ok(Arc::new(QqImageHttpClient::new()?))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Weak;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use gpui::{
        Context, IntoElement, Render, StyleRefinement, TestAppContext, div, img, prelude::*, px,
    };

    use super::*;
    use crate::settings::DEFAULT_LYRIC_BACKGROUND_BLUR_PERCENT;

    fn cover_style() -> BlurredCoverStyle {
        BlurredCoverStyle {
            background: gpui::rgb(0x1f2430).into(),
            glow_percent: DEFAULT_LYRIC_GLOW_PERCENT,
            blur_percent: DEFAULT_LYRIC_BACKGROUND_BLUR_PERCENT,
        }
    }

    struct BlurredCoverTestView {
        sources: Vec<BlurredCoverSource>,
        images: Rc<RefCell<hashbrown::HashMap<u64, Weak<RenderImage>>>>,
    }

    impl Render for BlurredCoverTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.images.borrow_mut().clear();
            div().children(self.sources.iter().cloned().map(|source| {
                let images = self.images.clone();
                let key = hash(&source);
                img(move |window: &mut Window, cx: &mut App| {
                    blurred_cover(source.clone(), window, cx).map(|result| {
                        result.inspect(|cover| {
                            images.borrow_mut().insert(key, Arc::downgrade(cover));
                        })
                    })
                })
                .size(px(64.))
            }))
        }
    }

    struct BlurredCoverTestRoot {
        cover: Entity<BlurredCoverTestView>,
        hidden: bool,
    }

    impl Render for BlurredCoverTestRoot {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .h(px(if self.hidden { 0. } else { 128. }))
                .overflow_hidden()
                .child(
                    self.cover
                        .clone()
                        .cached(StyleRefinement::default().size(px(128.))),
                )
        }
    }

    #[gpui::test]
    fn test_blurred_cover_lifetime(cx: &mut TestAppContext) {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("lyrune-background-{unique}"));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("cover.png");
        image::RgbImage::from_pixel(16, 16, image::Rgb([120, 80, 200]))
            .save(&path)
            .unwrap();
        let first = BlurredCoverSource {
            path: Arc::from(path.as_path()),
            style: cover_style(),
        };
        let second_path = root.join("second.png");
        std::fs::copy(&path, &second_path).unwrap();
        let mut second = BlurredCoverSource {
            path: Arc::from(second_path.as_path()),
            ..first.clone()
        };
        let images = Rc::new(RefCell::new(hashbrown::HashMap::new()));
        let cover = cx.new(|_| BlurredCoverTestView {
            sources: vec![first.clone()],
            images: images.clone(),
        });
        let (view, cx) = cx.add_window_view(|_, _| BlurredCoverTestRoot {
            cover: cover.clone(),
            hidden: false,
        });
        let draw_until_loaded = |count, cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
            assert_eq!(images.borrow().len(), count);
        };
        draw_until_loaded(1, cx);
        let first_image = images.borrow()[&hash(&first)].upgrade().unwrap();
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&first_image)));

        for hidden in [true, false] {
            view.update(cx, |view, cx| {
                view.hidden = hidden;
                cx.notify();
            });
            draw_until_loaded(1, cx);
            assert!(Arc::ptr_eq(
                &first_image,
                &images.borrow()[&hash(&first)].upgrade().unwrap()
            ));
        }

        cover.update(cx, |cover, cx| {
            cover.sources.push(second.clone());
            cx.notify();
        });
        draw_until_loaded(2, cx);
        let mut current = images.borrow()[&hash(&second)].upgrade().unwrap();
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&first_image)));
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&current)));

        cover.update(cx, |cover, cx| {
            cover.sources.remove(0);
            cx.notify();
        });
        draw_until_loaded(1, cx);
        assert!(!cx.update(|window, _| window.has_image_atlas_entry(&first_image)));
        let released = Arc::downgrade(&first_image);
        drop(first_image);
        assert!(released.upgrade().is_none());
        assert!(Arc::ptr_eq(
            &current,
            &images.borrow()[&hash(&second)].upgrade().unwrap()
        ));

        for style in [
            BlurredCoverStyle {
                blur_percent: 5,
                ..cover_style()
            },
            BlurredCoverStyle {
                glow_percent: 80,
                blur_percent: 5,
                ..cover_style()
            },
            BlurredCoverStyle {
                background: gpui::white(),
                glow_percent: 80,
                blur_percent: 5,
            },
        ] {
            second.style = style;
            cover.update(cx, |cover, cx| {
                cover.sources = vec![second.clone()];
                cx.notify();
            });
            draw_until_loaded(1, cx);
            assert!(!cx.update(|window, _| window.has_image_atlas_entry(&current)));
            let released = Arc::downgrade(&current);
            current = images.borrow()[&hash(&second)].upgrade().unwrap();
            assert!(released.upgrade().is_none());
        }
        cover.update(cx, |cover, cx| {
            cover.sources.clear();
            cx.notify();
        });
        draw_until_loaded(0, cx);
        assert!(!cx.update(|window, _| window.has_image_atlas_entry(&current)));
        let released = Arc::downgrade(&current);
        drop(current);
        assert!(released.upgrade().is_none());
        std::fs::remove_dir_all(root).unwrap();
    }

    struct CachedCover {
        source: Resource,
        renders: usize,
    }

    impl Render for CachedCover {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            img(ImageSource::Resource(self.source.clone())).size(px(64.))
        }
    }

    struct ImageCacheTestView {
        cache: Entity<CachedImageCache>,
        sidebar: Entity<CachedCover>,
        show_sidebar: bool,
        cover: Resource,
    }

    impl Render for ImageCacheTestView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .image_cache(self.cache.clone())
                .flex()
                .when(self.show_sidebar, |view| {
                    view.child(
                        self.sidebar
                            .clone()
                            .cached(StyleRefinement::default().size(px(64.))),
                    )
                })
                .child(img(ImageSource::Resource(self.cover.clone())).size(px(64.)))
        }
    }

    #[gpui::test]
    fn test_cached_cover_survives_eviction(cx: &mut TestAppContext) {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "lyrune-image-lifetime-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let sources = (0..6)
            .map(|index| {
                let path = root.join(format!("{index}.png"));
                image::RgbaImage::from_pixel(64, 64, image::Rgba([index * 40, 80, 200, 255]))
                    .save(&path)
                    .unwrap();
                Resource::from(path)
            })
            .collect::<Vec<_>>();
        let cache = cx.update(|cx| CachedImageCache::new(2, cx));
        let sidebar = cx.new(|_| CachedCover {
            source: sources[0].clone(),
            renders: 0,
        });
        let (view, cx) = cx.add_window_view(|_, _| ImageCacheTestView {
            cache: cache.clone(),
            sidebar: sidebar.clone(),
            show_sidebar: true,
            cover: sources[1].clone(),
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let key = hash(&sources[0]);
        let image = cache.read_with(cx, |cache, cx| {
            cache
                .items
                .peek(&key)
                .unwrap()
                .read(cx)
                .get()
                .unwrap()
                .unwrap()
        });
        let renders = sidebar.read_with(cx, |view, _| view.renders);
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&image)));

        for source in &sources[2..] {
            view.update(cx, |view, cx| {
                view.cover = source.clone();
                cx.notify();
            });
            cx.update(|window, cx| window.draw(cx).clear(cx));
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        }
        assert_eq!(sidebar.read_with(cx, |view, _| view.renders), renders);
        assert!(!cache.read_with(cx, |cache, _| cache.items.contains(&key)));
        assert!(
            cx.update(|window, _| window.has_image_atlas_entry(&image)),
            "cached view still uses the evicted image"
        );

        cache.update(cx, |cache, _| cache.set_capacity(1));
        sidebar.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        assert!(cx.update(|window, _| window.has_image_atlas_entry(&image)));

        view.update(cx, |view, cx| {
            view.show_sidebar = false;
            cx.notify();
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
        assert!(!cx.update(|window, _| window.has_image_atlas_entry(&image)));
        std::fs::remove_dir_all(root).unwrap();
    }

    struct MockHttpClient {
        calls: Arc<AtomicUsize>,
        body: Vec<u8>,
    }

    impl HttpClient for MockHttpClient {
        fn user_agent(&self) -> Option<&http_client::http::HeaderValue> {
            None
        }

        fn proxy(&self) -> Option<&Url> {
            None
        }

        fn send(
            &self,
            _request: Request<AsyncBody>,
        ) -> BoxFuture<'static, anyhow::Result<Response<AsyncBody>>> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let body = self.body.clone();
            Box::pin(async move {
                Ok(Response::builder()
                    .status(200)
                    .body(AsyncBody::from(body))?)
            })
        }
    }

    #[tokio::test]
    async fn reuses_cached_image_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "lyrune-image-cache-{}-{unique}",
            std::process::id()
        ));
        let calls = Arc::new(AtomicUsize::new(0));
        let client: Arc<dyn HttpClient> = Arc::new(MockHttpClient {
            calls: calls.clone(),
            body: b"image bytes".to_vec(),
        });
        let url = "https://example.com/cover.jpg".to_owned();

        let first = cache_image_file_at(&root, client.clone(), url.clone())
            .await
            .unwrap();
        let second = cache_image_file_at(&root, client, url).await.unwrap();

        assert_eq!(first, second);
        assert_eq!(tokio::fs::read(first).await.unwrap(), b"image bytes");
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        assert_eq!(image_cache_key("https://example.com/cover.jpg").len(), 32);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[test]
    fn exposes_cached_image_as_file_url() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "lyrune-cached-image-url-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let url = "https://example.com/cover.jpg";

        assert_eq!(cached_image_url_at(&root, url), None);
        let path = root.join(image_cache_key(url));
        std::fs::write(&path, b"image bytes").unwrap();
        let file_url = cached_image_url_at(&root, url).unwrap();
        assert_eq!(Url::parse(&file_url).unwrap().to_file_path().unwrap(), path);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn encodes_thumbnail_size_in_the_resource() {
        let url = "https://example.com/cover.jpg?quality=100";

        for size in CachedImageSize::ALL {
            let resource = format!("{url}{}", size.resource_suffix());
            assert_eq!(
                split_thumbnail_resource(&resource),
                (url.to_owned(), Some(size))
            );
        }
        assert_eq!(split_thumbnail_resource(url), (url.to_owned(), None));
    }

    #[test]
    fn selects_thumbnail_size_from_display_size_and_scale_factor() {
        assert_eq!(
            CachedImageSize::for_display_size(gpui::px(44.), 1.),
            Some(CachedImageSize::Px64)
        );
        assert_eq!(
            CachedImageSize::for_display_size(gpui::px(44.), 2.),
            Some(CachedImageSize::Px128)
        );
        assert_eq!(
            CachedImageSize::for_display_size(gpui::px(176.), 1.5),
            Some(CachedImageSize::Px512)
        );
        assert_eq!(CachedImageSize::for_display_size(gpui::px(520.), 1.), None);
    }

    #[test]
    fn creates_and_reuses_resized_thumbnail_file() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "lyrune-thumbnail-cache-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let original = root.join("original");
        image::RgbImage::from_pixel(320, 160, image::Rgb([120, 80, 200]))
            .save_with_format(&original, image::ImageFormat::Jpeg)
            .unwrap();
        let source = ThumbnailSource {
            original: Arc::from(original.as_path()),
            cache_key: "cover".to_owned(),
            size: CachedImageSize::Px64,
        };

        let thumbnail = cache_thumbnail_file_at(&root, source.clone()).unwrap();
        let decoded = image::ImageReader::open(&thumbnail)
            .unwrap()
            .with_guessed_format()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!((decoded.width(), decoded.height()), (64, 32));
        assert_eq!(thumbnail.file_name().unwrap(), "cover");

        std::fs::remove_file(original).unwrap();
        assert_eq!(cache_thumbnail_file_at(&root, source).unwrap(), thumbnail);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn neutral_covers_preserve_theme_background() {
        for gray in [0., 0.5, 1.] {
            let image = image::Rgba32FImage::from_pixel(8, 2, image::Rgba([gray, gray, gray, 1.]));
            for glow_percent in [DEFAULT_LYRIC_GLOW_PERCENT, 100] {
                let tinted = apply_cover_tint(
                    &image,
                    BlurredCoverStyle {
                        glow_percent,
                        ..cover_style()
                    },
                );
                assert!(tinted.pixels().all(|p| p.0 == [0x30, 0x24, 0x1f, 255]));
            }
        }
    }

    #[test]
    fn cover_tint_preserves_uniform_color() {
        for (background, direction) in [(0x303030, 1.), (0xeeeeee, -1.)] {
            let style = BlurredCoverStyle {
                background: gpui::rgb(background).into(),
                glow_percent: 100,
                ..cover_style()
            };
            let image = image::Rgba32FImage::from_pixel(16, 1, image::Rgba([1., 0., 0., 1.]));
            let image = apply_cover_tint(&image, style);
            let base = style.background.to_rgb();
            let base = Oklab::from_color(Srgb::new(base.r, base.g, base.b));
            let first = image.get_pixel(0, 0);
            assert!(image.pixels().all(|pixel| pixel == first));
            let [b, g, r, _] = first.0;
            let color: Oklab = Oklab::from_color(Srgb::new(r, g, b).into_format::<f32>());
            assert!(color.a > 0.);
            let shift = (color.l - base.l) * direction;
            assert!(shift > 0. && shift <= 0.16);
        }
    }

    #[test]
    fn high_glow_boosts_muted_colors_and_detail() {
        let image = image::Rgba32FImage::from_fn(2, 1, |x, _| {
            let gray = 0.3 + x as f32 * 0.08;
            image::Rgba([gray, gray, gray + 0.04, 1.])
        });
        let tint = |glow_percent| {
            let tinted = apply_cover_tint(
                &image,
                BlurredCoverStyle {
                    glow_percent,
                    ..cover_style()
                },
            );
            let [b, g, r, _] = tinted.get_pixel(0, 0).0;
            let detail = tinted.get_pixel(1, 0)[1].abs_diff(g);
            (b.abs_diff(r), detail)
        };
        let (color, detail) = tint(DEFAULT_LYRIC_GLOW_PERCENT);
        let (strong_color, strong_detail) = tint(80);
        let (max_color, max_detail) = tint(100);
        assert!(color < strong_color && strong_color < max_color);
        assert!(detail < strong_detail && strong_detail < max_detail);
        assert!(max_color - strong_color > strong_color - color);
        assert!(max_detail >= 3 * detail);
    }

    #[test]
    fn high_glow_keeps_blue_highlights_on_light_themes() {
        let mut image = image::Rgba32FImage::from_pixel(2, 1, image::Rgba([0.1, 0.1, 0.1, 1.]));
        image.put_pixel(1, 0, image::Rgba([0.25, 0.26, 0.28, 1.]));
        let tinted = apply_cover_tint(
            &image,
            BlurredCoverStyle {
                background: gpui::rgb(0xfcfcfc).into(),
                glow_percent: 100,
                ..cover_style()
            },
        );
        let [b, _, r, _] = tinted.get_pixel(1, 0).0;
        assert!(b > r);
    }

    #[test]
    fn light_theme_tint_keeps_a_smooth_gradient() {
        let image = image::Rgba32FImage::from_fn(128, 1, |x, _| {
            image::Rgba([1., x as f32 / 127., 16. / 255., 1.])
        });
        let image = apply_cover_tint(
            &image,
            BlurredCoverStyle {
                background: gpui::rgb(0xfcfcfc).into(),
                ..cover_style()
            },
        );
        for (left, right) in image.pixels().zip(image.pixels().skip(1)) {
            assert!(
                left.0.iter().zip(right.0).all(|(a, b)| a.abs_diff(b) <= 1),
                "{left:?} -> {right:?}"
            );
        }
    }

    #[test]
    fn creates_small_blurred_cover_in_memory() {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "lyrune-blurred-cover-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("cover.png");
        image::RgbaImage::from_pixel(16, 16, image::Rgba([120, 80, 200, 255]))
            .save(&source)
            .unwrap();

        let blurred = generate_blurred_cover(&source, cover_style()).unwrap();
        assert_eq!(blurred.size(0).width, 128.into());
        assert_eq!(blurred.size(0).height, 128.into());
        assert_eq!(blurred.as_bytes(0).map(<[u8]>::len), Some(128 * 128 * 4));
        assert_eq!(
            image::open(&source).unwrap().to_rgba8().get_pixel(0, 0).0,
            [120, 80, 200, 255]
        );
        std::fs::remove_dir_all(root).unwrap();
    }
}
