use crate::core::icons::{OutlineIconKind, render_outline_icon_svg};
use crate::core::preview::{generate_video_thumbnail, is_video_path};
use crate::core::theme::ThemePalette;
use gtk4::prelude::*;
use gtk4::{ContentFit, Image, Picture, Stack, gdk, gdk_pixbuf, glib};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::SystemTime;

const MAX_THUMB_CACHE: usize = 240;
const MAX_PREVIEW_CACHE: usize = 32;

struct CacheEntry {
    texture: gdk::Texture,
    last_used: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ImageSize {
    Thumbnail,
    Preview,
    Full,
}

impl ImageSize {
    fn max_dim(self) -> i32 {
        match self {
            Self::Thumbnail => 160,
            Self::Preview => 520,
            Self::Full => 1920,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct CacheKey {
    path: PathBuf,
    modified: Option<SystemTime>,
    size: ImageSize,
}

struct DecodeRequest {
    key: CacheKey,
}

struct DecodedImage {
    key: CacheKey,
    width: i32,
    height: i32,
    rowstride: usize,
    has_alpha: bool,
    bytes: Vec<u8>,
}

pub struct ReadyImage {
    pub path: PathBuf,
    pub size: ImageSize,
    pub texture: gdk::Texture,
}

type ThumbWaiter = (glib::WeakRef<Stack>, glib::WeakRef<Picture>);

pub struct MediaManager {
    palette: RefCell<ThemePalette>,
    outline_cache: RefCell<HashMap<(OutlineIconKind, u32), gdk::Texture>>,
    thumb_cache: RefCell<HashMap<CacheKey, CacheEntry>>,
    preview_cache: RefCell<HashMap<CacheKey, CacheEntry>>,
    access_tick: Cell<u64>,
    in_flight: RefCell<HashSet<CacheKey>>,
    thumb_waiters: RefCell<HashMap<PathBuf, Vec<ThumbWaiter>>>,
    image_tx: Sender<DecodeRequest>,
    video_tx: Sender<DecodeRequest>,
    rx: Receiver<DecodedImage>,
}

impl MediaManager {
    pub fn new(palette: ThemePalette, on_ready: Arc<dyn Fn() + Send + Sync>) -> Self {
        let (image_tx, image_rx) = mpsc::channel::<DecodeRequest>();
        let (video_tx, video_rx) = mpsc::channel::<DecodeRequest>();
        let (res_tx, rx) = mpsc::channel::<DecodedImage>();

        let res_tx_img = res_tx.clone();
        let notify_img = on_ready.clone();
        let _ = thread::Builder::new()
            .name("nixfile-media-image-worker".to_string())
            .spawn(move || {
                while let Ok(req) = image_rx.recv() {
                    if let Some(decoded) = decode_image(&req.key) {
                        if res_tx_img.send(decoded).is_err() {
                            break;
                        }
                        notify_img();
                    }
                }
            });

        let _ = thread::Builder::new()
            .name("nixfile-media-video-worker".to_string())
            .spawn(move || {
                while let Ok(req) = video_rx.recv() {
                    if let Some(decoded) = decode_image(&req.key) {
                        if res_tx.send(decoded).is_err() {
                            break;
                        }
                        on_ready();
                    }
                }
            });

        Self {
            palette: RefCell::new(palette),
            outline_cache: RefCell::new(HashMap::new()),
            thumb_cache: RefCell::new(HashMap::new()),
            preview_cache: RefCell::new(HashMap::new()),
            access_tick: Cell::new(0),
            in_flight: RefCell::new(HashSet::new()),
            thumb_waiters: RefCell::new(HashMap::new()),
            image_tx,
            video_tx,
            rx,
        }
    }

    fn next_tick(&self) -> u64 {
        let next = self.access_tick.get().wrapping_add(1);
        self.access_tick.set(next);
        next
    }

    pub fn update_palette(&self, palette: ThemePalette) {
        *self.palette.borrow_mut() = palette;
        self.outline_cache.borrow_mut().clear();
    }

    pub fn clear_image_cache(&self) {
        self.thumb_cache.borrow_mut().clear();
        self.preview_cache.borrow_mut().clear();
    }

    pub fn outline_icon(&self, kind: OutlineIconKind, pixel_size: i32) -> Option<gdk::Texture> {
        let render_px = ((pixel_size.max(16) as u32) * 2).clamp(32, 256);
        let cache_key = (kind, render_px);
        if let Some(tex) = self.outline_cache.borrow().get(&cache_key) {
            return Some(tex.clone());
        }

        let stroke = {
            let palette = self.palette.borrow();
            if kind.is_folder() {
                palette.primary.clone()
            } else {
                palette.text.clone()
            }
        };
        let svg = render_outline_icon_svg(kind, &stroke, render_px);
        let bytes = glib::Bytes::from_owned(svg.into_bytes());
        let tex = gdk::Texture::from_bytes(&bytes).ok()?;
        self.outline_cache.borrow_mut().insert(cache_key, tex.clone());
        Some(tex)
    }

    pub fn bind_outline_icon(&self, image: &Image, kind: OutlineIconKind, pixel_size: i32) {
        if let Some(tex) = self.outline_icon(kind, pixel_size) {
            image.set_paintable(Some(&tex));
        }
        image.set_pixel_size(pixel_size);
    }

    pub fn cached_image(
        &self,
        path: &Path,
        modified: Option<SystemTime>,
        size: ImageSize,
    ) -> Option<gdk::Texture> {
        let key = CacheKey {
            path: path.to_path_buf(),
            modified,
            size,
        };
        let tick = self.next_tick();
        let cache = match size {
            ImageSize::Thumbnail => &self.thumb_cache,
            ImageSize::Preview | ImageSize::Full => &self.preview_cache,
        };
        let mut cache = cache.borrow_mut();
        cache.get_mut(&key).map(|entry| {
            entry.last_used = tick;
            entry.texture.clone()
        })
    }

    pub fn request_image(
        &self,
        path: PathBuf,
        modified: Option<SystemTime>,
        size: ImageSize,
    ) -> Option<gdk::Texture> {
        if let Some(tex) = self.cached_image(&path, modified, size) {
            return Some(tex);
        }
        let is_video = is_video_path(&path);
        let key = CacheKey {
            path,
            modified,
            size,
        };
        if self.in_flight.borrow_mut().insert(key.clone()) {
            let sender = if is_video {
                &self.video_tx
            } else {
                &self.image_tx
            };
            let _ = sender.send(DecodeRequest { key });
        }
        None
    }

    pub fn bind_thumbnail(
        &self,
        stack: &Stack,
        picture: &Picture,
        path: &Path,
        modified: Option<SystemTime>,
    ) {
        let path_tag = path.to_string_lossy().into_owned();
        picture.set_tooltip_text(Some(&path_tag));

        if let Some(tex) = self.request_image(path.to_path_buf(), modified, ImageSize::Thumbnail) {
            picture.set_content_fit(ContentFit::Cover);
            picture.set_paintable(Some(&tex));
            stack.set_visible_child_name("thumb");
            return;
        }

        stack.set_visible_child_name("icon");
        self.thumb_waiters
            .borrow_mut()
            .entry(path.to_path_buf())
            .or_default()
            .push((stack.downgrade(), picture.downgrade()));
    }

    pub fn poll_ready(&self) -> Vec<ReadyImage> {
        let mut ready = Vec::new();
        while let Ok(decoded) = self.rx.try_recv() {
            self.in_flight.borrow_mut().remove(&decoded.key);

            let format = if decoded.has_alpha {
                gdk::MemoryFormat::R8g8b8a8
            } else {
                gdk::MemoryFormat::R8g8b8
            };
            let gbytes = glib::Bytes::from_owned(decoded.bytes);
            let texture = gdk::MemoryTexture::new(
                decoded.width,
                decoded.height,
                format,
                &gbytes,
                decoded.rowstride,
            );
            let texture: gdk::Texture = texture.upcast();

            {
                let tick = self.next_tick();
                let (cache_cell, limit) = match decoded.key.size {
                    ImageSize::Thumbnail => (&self.thumb_cache, MAX_THUMB_CACHE),
                    ImageSize::Preview | ImageSize::Full => (&self.preview_cache, MAX_PREVIEW_CACHE),
                };
                let mut cache = cache_cell.borrow_mut();
                if cache.len() >= limit && !cache.contains_key(&decoded.key) {
                    evict_lru_entries(&mut cache, (limit / 4).max(1));
                }
                cache.insert(
                    decoded.key.clone(),
                    CacheEntry {
                        texture: texture.clone(),
                        last_used: tick,
                    },
                );
            }

            if decoded.key.size == ImageSize::Thumbnail
                && let Some(waiters) = self.thumb_waiters.borrow_mut().remove(&decoded.key.path)
            {
                let expected_tag = decoded.key.path.to_string_lossy();
                for (weak_stack, weak_pic) in waiters {
                    if let (Some(stack), Some(pic)) = (weak_stack.upgrade(), weak_pic.upgrade())
                        && pic.tooltip_text().as_deref() == Some(expected_tag.as_ref())
                    {
                        pic.set_content_fit(ContentFit::Cover);
                        pic.set_paintable(Some(&texture));
                        stack.set_visible_child_name("thumb");
                    }
                }
            }

            ready.push(ReadyImage {
                path: decoded.key.path,
                size: decoded.key.size,
                texture,
            });
        }
        ready
    }
}

fn evict_lru_entries(cache: &mut HashMap<CacheKey, CacheEntry>, count: usize) {
    let mut keys_by_age: Vec<(u64, CacheKey)> = cache
        .iter()
        .map(|(key, entry)| (entry.last_used, key.clone()))
        .collect();
    keys_by_age.sort_by_key(|(last_used, _)| *last_used);
    for (_, key) in keys_by_age.into_iter().take(count) {
        cache.remove(&key);
    }
}

fn decode_image(key: &CacheKey) -> Option<DecodedImage> {
    let max_dim = key.size.max_dim();
    let source_path = if is_video_path(&key.path) {
        generate_video_thumbnail(&key.path, key.modified, max_dim)?
    } else {
        key.path.clone()
    };
    let pixbuf =
        gdk_pixbuf::Pixbuf::from_file_at_scale(&source_path, max_dim, max_dim, true).ok()?;
    let pixbuf = pixbuf.apply_embedded_orientation().unwrap_or(pixbuf);

    let width = pixbuf.width();
    let height = pixbuf.height();
    let rowstride = pixbuf.rowstride() as usize;
    let has_alpha = pixbuf.has_alpha();
    if width <= 0 || height <= 0 || pixbuf.bits_per_sample() != 8 {
        return None;
    }

    let bytes = pixbuf.read_pixel_bytes().to_vec();
    Some(DecodedImage {
        key: key.clone(),
        width,
        height,
        rowstride,
        has_alpha,
        bytes,
    })
}
