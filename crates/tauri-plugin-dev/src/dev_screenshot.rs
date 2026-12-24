//! Developer CLI `screenshot`: a PNG of this app's WebView only, never of the screen or of other
//! apps.

use base64::Engine as _;
use dev_ipc::{ScreenshotResult, WINDOW_TIMEOUT};
use tauri::{Runtime, WebviewWindow};
use tokio::sync::oneshot;

use crate::dev_cli::{dispatch, internal, Failure};

fn failed(message: impl ToString) -> Failure {
    ("capture_failed", message.to_string())
}

fn check<R: Runtime>(window: &WebviewWindow<R>) -> Result<(), Failure> {
    if !window.is_visible().map_err(internal)? {
        return Err(("window_hidden", "the window is hidden".to_owned()));
    }
    if window.is_minimized().map_err(internal)? {
        return Err(("window_minimized", "the window is minimized".to_owned()));
    }
    let size = window.inner_size().map_err(internal)?;
    if size.width == 0 || size.height == 0 {
        return Err(failed("the window has no size"));
    }
    Ok(())
}

/// A captured image: PNG bytes and its size.
struct Png {
    bytes: Vec<u8>,
    width: u32,
    height: u32,
}

async fn receive<T>(rx: oneshot::Receiver<Result<T, String>>) -> Result<T, Failure> {
    tokio::time::timeout(WINDOW_TIMEOUT, rx)
        .await
        .map_err(|_| ("timeout", "the webview did not answer".to_owned()))?
        .map_err(|_| failed("the webview did not answer"))?
        .map_err(failed)
}

#[cfg(target_os = "linux")]
async fn capture_png<R: Runtime>(window: &WebviewWindow<R>) -> Result<Png, Failure> {
    use image::ImageEncoder as _;
    use webkit2gtk::{SnapshotOptions, SnapshotRegion, WebViewExt};

    let (tx, rx) = oneshot::channel();
    // GTK may only be used on the main thread, where `with_webview` runs
    dispatch(window, move |window, _| {
        check(&window)?;
        window
            .with_webview(move |webview| {
                webview.inner().snapshot(
                    SnapshotRegion::Visible,
                    SnapshotOptions::NONE,
                    None::<&gdk::gio::Cancellable>,
                    move |result| {
                        let _ = tx.send(
                            result
                                .map_err(|_| "the snapshot failed".to_owned())
                                .and_then(rgba),
                        );
                    },
                );
            })
            .map_err(internal)
    })
    .await?;
    let (pixels, width, height) = receive(rx).await?;
    tauri::async_runtime::spawn_blocking(move || {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes)
            .write_image(&pixels, width, height, image::ExtendedColorType::Rgba8)
            .map_err(failed)?;
        Ok(Png {
            bytes,
            width,
            height,
        })
    })
    .await
    .map_err(internal)?
}

/// Tightly packed RGBA of a snapshot surface.
#[cfg(target_os = "linux")]
fn rgba(surface: gdk::cairo::Surface) -> Result<(Vec<u8>, u32, u32), String> {
    let image = gdk::cairo::ImageSurface::try_from(surface.clone())
        .map_err(|_| "the snapshot is not an image".to_owned())?;
    let (width, height) = (image.width(), image.height());
    if width <= 0 || height <= 0 {
        return Err("the snapshot is empty".to_owned());
    }
    let pixbuf = gdk::pixbuf_get_from_surface(&surface, 0, 0, width, height)
        .ok_or("the snapshot could not be read")?;
    let (width, height) = (pixbuf.width() as usize, pixbuf.height() as usize);
    let stride = pixbuf.rowstride() as usize;
    let channels = pixbuf.n_channels() as usize;
    let has_alpha = pixbuf.has_alpha();
    let data = pixbuf.read_pixel_bytes();
    let mut pixels = Vec::with_capacity(width * height * 4);
    for row in 0..height {
        for column in 0..width {
            let at = row * stride + column * channels;
            let pixel = data
                .get(at..at + channels)
                .ok_or("the snapshot is too short")?;
            let alpha = if has_alpha { pixel[3] } else { 255 };
            pixels.extend_from_slice(&[pixel[0], pixel[1], pixel[2], alpha]);
        }
    }
    if pixels.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 0) {
        return Err("the snapshot is transparent".to_owned());
    }
    Ok((pixels, width as u32, height as u32))
}

#[cfg(windows)]
async fn capture_png<R: Runtime>(window: &WebviewWindow<R>) -> Result<Png, Failure> {
    let (tx, rx) = oneshot::channel();
    dispatch(window, move |window, _| {
        check(&window)?;
        window
            .with_webview(move |webview| windows_capture::capture(webview, tx))
            .map_err(internal)
    })
    .await?;
    let bytes = receive(rx).await?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(failed("the webview did not return a PNG"));
    }
    let image = image::load_from_memory_with_format(&bytes, image::ImageFormat::Png)
        .map_err(failed)?
        .into_rgba8();
    let (width, height) = image.dimensions();
    if width == 0 || height == 0 {
        return Err(failed("the image is empty"));
    }
    if image.pixels().all(|pixel| pixel[3] == 0) {
        return Err(failed("the snapshot is transparent"));
    }
    Ok(Png {
        bytes,
        width,
        height,
    })
}

#[cfg(windows)]
mod windows_capture {
    use tokio::sync::oneshot;
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};
    use windows::Win32::UI::Shell::SHCreateMemStream;

    type Done = oneshot::Sender<Result<Vec<u8>, String>>;

    fn read_all(stream: &IStream) -> windows::core::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        // SAFETY: the pointers and lengths describe `chunk` and `read`.
        unsafe {
            stream.Seek(0, STREAM_SEEK_SET, None)?;
            loop {
                let mut read = 0u32;
                stream
                    .Read(
                        chunk.as_mut_ptr().cast(),
                        chunk.len() as u32,
                        Some(&mut read),
                    )
                    .ok()?;
                if read == 0 {
                    return Ok(bytes);
                }
                bytes.extend_from_slice(&chunk[..read as usize]);
            }
        }
    }

    /// Runs on the UI thread. A failure to start drops `done`, which the caller reports.
    pub fn capture(webview: tauri::webview::PlatformWebview, done: Done) {
        // SAFETY: COM calls on the UI thread; the stream lives in the completion handler.
        let started = unsafe {
            let Some(stream) = SHCreateMemStream(None) else {
                let _ = done.send(Err("cannot create a memory stream".to_owned()));
                return;
            };
            webview.controller().CoreWebView2().and_then(|core| {
                let target = stream.clone();
                let handler = CapturePreviewCompletedHandler::create(Box::new(move |status| {
                    let result = status.and_then(|()| read_all(&stream));
                    let _ = done.send(result.map_err(|e| e.to_string()));
                    Ok(())
                }));
                core.CapturePreview(
                    COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                    &target,
                    &handler,
                )
            })
        };
        if let Err(e) = started {
            eprintln!("dev cli: capture failed to start: {e}");
        }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
async fn capture_png<R: Runtime>(_window: &WebviewWindow<R>) -> Result<Png, Failure> {
    Err(failed("unsupported platform"))
}

pub async fn capture<R: Runtime>(window: &WebviewWindow<R>) -> Result<ScreenshotResult, Failure> {
    let png = capture_png(window).await?;
    dispatch(window, |window, _| check(&window)).await?;
    if png.bytes.is_empty() {
        return Err(failed("the image is empty"));
    }
    Ok(ScreenshotResult {
        bytes: png.bytes.len(),
        width: png.width,
        height: png.height,
        png_base64: base64::engine::general_purpose::STANDARD.encode(&png.bytes),
    })
}
