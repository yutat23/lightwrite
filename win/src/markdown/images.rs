//! Only the current Rich Edit page retains thumbnails. WIC decodes and scales off the UI thread.
use super::*;
use lightwrite_core::markdown::{image, Page};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, STREAM_SEEK_END,
    STREAM_SEEK_SET,
};
use windows::Win32::UI::Shell::SHCreateMemStream;

pub(super) struct Thumbnail {
    pub width: u32,
    pub height: u32,
    pub png: Vec<u8>,
}
pub(super) type Cache = HashMap<String, Arc<Thumbnail>>;

fn thumbnail(data: &[u8]) -> Option<Thumbnail> {
    // SAFETY: all COM interfaces and streams live on this initialized worker.
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let input = SHCreateMemStream(Some(data))?;
        let decoder = factory
            .CreateDecoderFromStream(&input, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let (mut width, mut height) = (0, 0);
        frame.GetSize(&mut width, &mut height).ok()?;
        if width == 0 || height == 0 || width > 32_000_000 / height {
            return None;
        }
        let side = width.max(height).max(1024);
        width = (width as u64 * 1024 / side as u64).max(1) as u32;
        height = (height as u64 * 1024 / side as u64).max(1) as u32;
        let scale = factory.CreateBitmapScaler().ok()?;
        scale
            .Initialize(&frame, width, height, WICBitmapInterpolationModeFant)
            .ok()?;
        let pixels = WICConvertBitmapSource(&GUID_WICPixelFormat32bppBGRA, &scale).ok()?;
        let out = CreateStreamOnHGlobal(HGLOBAL::default(), true).ok()?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).ok()?;
        encoder.Initialize(&out, WICBitmapEncoderNoCache).ok()?;
        let (mut dst, mut options) = (None, None);
        encoder.CreateNewFrame(&mut dst, &mut options).ok()?;
        let dst = dst?;
        dst.Initialize(options.as_ref()).ok()?;
        dst.SetSize(width, height).ok()?;
        let mut format = GUID_WICPixelFormat32bppBGRA;
        dst.SetPixelFormat(&mut format).ok()?;
        dst.WriteSource(&pixels, std::ptr::null()).ok()?;
        dst.Commit().ok()?;
        encoder.Commit().ok()?;
        let mut size = 0;
        out.Seek(0, STREAM_SEEK_END, Some(&mut size)).ok()?;
        if size == 0 || size > 5 << 20 {
            return None;
        }
        out.Seek(0, STREAM_SEEK_SET, None).ok()?;
        let mut bytes = vec![0u8; size as usize];
        let mut n = 0;
        out.Read(bytes.as_mut_ptr().cast(), size as u32, Some(&mut n))
            .ok()
            .ok()?;
        if n as u64 != size {
            return None;
        }
        Some(Thumbnail {
            width,
            height,
            png: bytes,
        })
    }
}

struct Worker {
    tx: mpsc::Sender<(String, bool)>,
    rx: Receiver<(String, Option<Thumbnail>)>,
    stop: CancelToken,
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl Worker {
    fn start(path: Option<PathBuf>) -> Option<Self> {
        let (tx, requests) = mpsc::channel::<(String, bool)>();
        let (results, rx) = mpsc::sync_channel(1);
        let stop = CancelToken::new();
        let token = stop.clone();
        std::thread::Builder::new()
            .name("markdown-images".into())
            .spawn(move || {
                let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                for (key, clicked) in requests {
                    if token.is_cancelled() {
                        break;
                    }
                    let thumb = if com {
                        image::read(path.as_deref(), &key, clicked).and_then(|data| thumbnail(&data))
                    } else {
                        None
                    };
                    if results.send((key, thumb)).is_err() {
                        break;
                    }
                }
                if com {
                    unsafe { CoUninitialize() }
                }
            })
            .ok()?;
        Some(Self { tx, rx, stop })
    }
}

#[derive(Default)]
pub(super) struct Images {
    path: Option<PathBuf>,
    worker: Option<Worker>,
    pending: HashSet<String>,
    failed: HashSet<String>,
    pub cache: Cache,
}

impl Images {
    pub fn pending(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn show(&mut self, page: Page<'_>, path: Option<PathBuf>) {
        let images = page
            .blocks
            .iter()
            .flat_map(|b| &b.spans)
            .filter_map(|s| s.image.as_ref())
            .take(16);
        let wanted: HashSet<_> = images.clone().map(|i| i.src.as_str()).collect();
        if self.path != path || wanted.is_empty() {
            *self = Self::default();
            self.path = path;
        }
        self.cache.retain(|k, _| wanted.contains(k.as_str()));
        self.failed.retain(|k| wanted.contains(k.as_str()));
        if self.pending.iter().any(|k| !wanted.contains(k.as_str())) {
            self.worker = None;
            self.pending.clear();
        }
        for img in images {
            if !img.remote && self.path.is_some() && !self.failed.contains(&img.src) {
                self.request(&img.src, false);
            }
        }
    }

    pub fn request(&mut self, key: &str, clicked: bool) {
        if self.cache.contains_key(key) || self.pending.contains(key) {
            return;
        }
        if self.worker.is_none() {
            self.worker = Worker::start(self.path.clone())
        }
        if let Some(w) = &self.worker {
            if w.tx.send((key.to_owned(), clicked)).is_ok() {
                self.pending.insert(key.to_owned());
            }
        }
    }

    pub fn poll(&mut self) -> bool {
        let Some(worker) = &self.worker else {
            return false;
        };
        let mut changed = false;
        while !self.pending.is_empty() {
            let (key, result) = match worker.rx.try_recv() {
                Ok(pair) => pair,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.pending.clear();
                    break;
                }
            };
            self.pending.remove(&key);
            let cost = |t: &Thumbnail| (t.width * t.height * 4) as usize + t.png.len();
            let used: usize = self.cache.values().map(|t| cost(t)).sum();
            if let Some(t) = result.filter(|t| used + cost(t) <= 16 << 20) {
                self.cache.insert(key, Arc::new(t));
                changed = true;
            } else {
                self.failed.insert(key);
            }
        }
        if !self.pending() {
            self.worker = None;
        }
        changed
    }
}
