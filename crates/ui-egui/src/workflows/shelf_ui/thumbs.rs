//! Background thumbnail generator and disk cache bridge for the Document Shelf.
//!
//! Renders PDF first pages via `pdfcraft_render::RenderPool` and decodes raster images via
//! `craft_image_codecs` on a dedicated worker thread so the UI thread never blocks.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use craft_image_codecs::{ChannelLayout, DecodeOptions, EncodeOptions, Format, Image, Limits, SampleType, decode_with, encode};
use pdfcraft_engine::shelf::{ShelfEntry, ShelfItemKind, ThumbnailCache, ThumbnailKey};
use pdfcraft_render::{RenderConfig, RenderPool, RenderRequest};

/// Longest side (pixels) of generated shelf thumbnails.
pub(super) const THUMB_MAX_SIDE: u32 = 320;
const MAX_SOURCE_BYTES: u64 = 128 * 1024 * 1024;

/// Decoded RGBA image ready to upload as an `egui::TextureHandle`.
pub(super) struct ThumbPixels {
    pub(super) key: String,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) rgba: Vec<u8>,
}

/// Completion event emitted by [`ThumbWorker`].
pub(super) enum ThumbEvent {
    Ready(ThumbPixels),
    Failed { key: String },
}

struct ThumbRequest {
    key: String,
    cache_key: ThumbnailKey,
    path: PathBuf,
    kind: ShelfItemKind,
}

/// Single-thread background worker backed by an optional on-disk [`ThumbnailCache`].
pub(super) struct ThumbWorker {
    tx: Sender<ThumbRequest>,
    rx: Receiver<ThumbEvent>,
    in_flight: HashSet<String>,
    _handle: Option<JoinHandle<()>>,
}

impl ThumbWorker {
    pub(super) fn start(cache_dir: Option<PathBuf>) -> Option<Self> {
        let (req_tx, req_rx) = mpsc::channel::<ThumbRequest>();
        let (evt_tx, evt_rx) = mpsc::channel::<ThumbEvent>();
        let handle = thread::Builder::new()
            .name("pdfcraft-shelf-thumbs".into())
            .spawn(move || {
                let cache = cache_dir.and_then(|d| ThumbnailCache::open_default(d).ok());
                while let Ok(req) = req_rx.recv() {
                    let event = match render_or_load(&req, cache.as_ref()) {
                        Ok((width, height, rgba)) => ThumbEvent::Ready(ThumbPixels { key: req.key, width, height, rgba }),
                        Err(err) => {
                            log::debug!("shelf thumbnail failed for {}: {err}", req.path.display());
                            ThumbEvent::Failed { key: req.key }
                        }
                    };
                    if evt_tx.send(event).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { tx: req_tx, rx: evt_rx, in_flight: HashSet::new(), _handle: Some(handle) })
    }

    pub(super) fn request(&mut self, entry: &ShelfEntry) {
        let cache_key = ThumbnailKey::for_entry(&entry.path, entry.size_bytes, entry.modified, THUMB_MAX_SIDE);
        let key = cache_key.as_str().to_owned();
        if self.in_flight.contains(&key) {
            return;
        }
        let req = ThumbRequest { key: key.clone(), cache_key, path: entry.path.clone(), kind: entry.kind };
        if self.tx.send(req).is_ok() {
            self.in_flight.insert(key);
        }
    }

    pub(super) fn drain(&mut self) -> Vec<ThumbEvent> {
        let mut out = Vec::new();
        while let Ok(evt) = self.rx.try_recv() {
            match &evt {
                ThumbEvent::Ready(p) => {
                    self.in_flight.remove(&p.key);
                }
                ThumbEvent::Failed { key } => {
                    self.in_flight.remove(key);
                }
            }
            out.push(evt);
        }
        out
    }
}

pub(super) fn key_for(entry: &ShelfEntry) -> String {
    ThumbnailKey::for_entry(&entry.path, entry.size_bytes, entry.modified, THUMB_MAX_SIDE).as_str().to_owned()
}

fn render_or_load(req: &ThumbRequest, cache: Option<&ThumbnailCache>) -> Result<(u32, u32, Vec<u8>), String> {
    if let Some(cache) = cache
        && let Some(png) = cache.get(&req.cache_key)
        && let Ok(img) = decode_png_rgba(&png)
    {
        return Ok(img);
    }
    let (w, h, rgba) = match req.kind {
        ShelfItemKind::Pdf => render_pdf_first_page(&req.path)?,
        ShelfItemKind::Image => render_image_file(&req.path)?,
    };
    if let Some(cache) = cache
        && let Ok(img) = Image::from_u8(w, h, ChannelLayout::Rgba, rgba.clone())
        && let Ok(png) = encode(&img, Format::Png, &EncodeOptions::default())
    {
        let _ = cache.put(&req.cache_key, &png);
    }
    Ok((w, h, rgba))
}

fn read_capped(path: &std::path::Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_SOURCE_BYTES {
        return Err(format!("file too large for thumbnail ({} bytes)", meta.len()));
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

fn render_pdf_first_page(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = std::sync::Arc::new(read_capped(path)?);
    let info = pdfcraft_render::inspect(bytes.clone(), None).map_err(|e| e.to_string())?;
    let (pw, ph) = info.pages.first().map(|p| (p.width, p.height)).ok_or_else(|| "empty PDF".to_owned())?;
    let max_dim = pw.max(ph).max(1.0);
    let scale = (THUMB_MAX_SIDE as f32 / max_dim).clamp(0.05, 4.0);
    let pool = RenderPool::new(bytes, 1, RenderConfig::default()).without_replacements();
    pool.set_queue(vec![RenderRequest { page: 0, scale, tag: 1, ..Default::default() }]);
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(out) = pool.try_recv() {
            if let Some(err) = out.error {
                return Err(err);
            }
            if out.width == 0 || out.height == 0 {
                return Err("empty rendered thumbnail".into());
            }
            return Ok((out.width, out.height, out.rgba.to_vec()));
        }
        if pool.is_inline() || std::time::Instant::now() > deadline {
            return Err("thumbnail render timed out".into());
        }
        thread::sleep(Duration::from_millis(8));
    }
}

fn render_image_file(path: &std::path::Path) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = read_capped(path)?;
    decode_and_fit(&bytes, THUMB_MAX_SIDE)
}

fn decode_png_rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let opts = DecodeOptions { limits: Limits::default(), ..DecodeOptions::default() };
    let img = decode_with(bytes, &opts).map_err(|e| e.to_string())?;
    let rgba = img.convert(ChannelLayout::Rgba, SampleType::U8);
    Ok((rgba.width(), rgba.height(), rgba.data().to_vec()))
}

fn decode_and_fit(bytes: &[u8], max_side: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let opts = DecodeOptions { limits: Limits::default(), ..DecodeOptions::default() };
    let img = decode_with(bytes, &opts).map_err(|e| e.to_string())?;
    let rgba = img.convert(ChannelLayout::Rgba, SampleType::U8);
    let (sw, sh) = (rgba.width(), rgba.height());
    let src = rgba.data();
    if sw == 0 || sh == 0 {
        return Err("empty image".into());
    }
    if sw <= max_side && sh <= max_side {
        return Ok((sw, sh, src.to_vec()));
    }
    let ratio = max_side as f32 / sw.max(sh) as f32;
    let dw = (sw as f32 * ratio).round().max(1.0) as u32;
    let dh = (sh as f32 * ratio).round().max(1.0) as u32;
    let mut dst = vec![0u8; (dw as usize) * (dh as usize) * 4];
    for y in 0..dh {
        let sy = ((y as u64) * (sh as u64) / (dh as u64)).min((sh - 1) as u64) as usize;
        for x in 0..dw {
            let sx = ((x as u64) * (sw as u64) / (dw as u64)).min((sw - 1) as u64) as usize;
            let si = (sy * sw as usize + sx) * 4;
            let di = (y as usize * dw as usize + x as usize) * 4;
            dst[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    Ok((dw, dh, dst))
}
