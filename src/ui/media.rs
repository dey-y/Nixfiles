use crate::core::icons::{OutlineIconKind, render_outline_icon_svg};
use crate::core::preview::{generate_video_thumbnail, is_video_path};
use crate::core::theme::ThemePalette;
use gtk4::prelude::*;
use gtk4::{ContentFit, Image, Picture, Stack, gdk, gdk_pixbuf, glib};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;
use std::time::SystemTime;

const MAX_THUMB_CACHE: usize = 240;
const MAX_PREVIEW_CACHE: usize = 32;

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
    image_cache: RefCell<HashMap<CacheKey, gdk::Texture>>,
    in_flight: RefCell<HashSet<CacheKey>>,
    thumb_waiters: RefCell<HashMap<PathBuf, Vec<ThumbWaiter>>>,
    tx: Sender<DecodeRequest>,
    rx: Receiver<DecodedImage>,
}

impl MediaManager {
    pub fn new(palette: ThemePalette) -> Self {
        let (tx, req_rx) = mpsc::channel::<DecodeRequest>();
        let (res_tx, rx) = mpsc::channel::<DecodedImage>();

        let _ = thread::Builder::new()
            .name("nixfile-media-worker".to_string())
            .spawn(move || {
                while let Ok(req) = req_rx.recv() {
                    if let Some(decoded) = decode_image(&req.key)
                        && res_tx.send(decoded).is_err()
                    {
                        break;
                    }
                }
            });

        Self {
            palette: RefCell::new(palette),
            outline_cache: RefCell::new(HashMap::new()),
            image_cache: RefCell::new(HashMap::new()),
            in_flight: RefCell::new(HashSet::new()),
            thumb_waiters: RefCell::new(HashMap::new()),
            tx,
            rx,
        }
    }

    pub fn update_palette(&self, palette: ThemePalette) {
        *self.palette.borrow_mut() = palette;
        self.outline_cache.borrow_mut().clear();
    }

    pub fn clear_image_cache(&self) {
        self.image_cache.borrow_mut().clear();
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
        self.image_cache.borrow().get(&key).cloned()
    }

    pub fn request_image(
        &self,
        path: PathBuf,
        modified: Option<SystemTime>,
        size: ImageSize,
    ) -> Option<gdk::Texture> {
        let key = CacheKey {
            path,
            modified,
            size,
        };
        if let Some(tex) = self.image_cache.borrow().get(&key) {
            return Some(tex.clone());
        }
        if self.in_flight.borrow_mut().insert(key.clone()) {
            let _ = self.tx.send(DecodeRequest { key });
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
                let mut cache = self.image_cache.borrow_mut();
                let limit = match decoded.key.size {
                    ImageSize::Thumbnail => MAX_THUMB_CACHE,
                    ImageSize::Preview | ImageSize::Full => MAX_PREVIEW_CACHE,
                };
                if cache.len() >= limit {
                    cache.retain(|k, _| k.size != decoded.key.size);
                }
                cache.insert(decoded.key.clone(), texture.clone());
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
