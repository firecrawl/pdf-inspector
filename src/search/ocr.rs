//! Selective OCR for the search path (feature `ocr`): pages whose native text
//! is missing are rendered with PDFium and read with the crate's PP-OCR engine.
//! Each recognised line becomes an [`Item`] in the rendered page's frame (top-left
//! origin, y down, PDF points), which is the frame [`super::order`] reads.

use std::sync::{Arc, OnceLock};

use super::{Item, Page};
use crate::vision::{
    run_ocr_pages, OarOcrEngine, OcrMode, OcrOptions, PdfiumRenderer, RenderOptions,
    RenderPixelFormat,
};

/// Pages rendered and recognised per batch: bounds the bitmaps held at once.
const BATCH_PAGES: usize = 8;

fn renderer() -> Result<&'static PdfiumRenderer, String> {
    static RENDERER: OnceLock<Result<PdfiumRenderer, String>> = OnceLock::new();
    RENDERER
        .get_or_init(|| PdfiumRenderer::load().map_err(|e| format!("PDFium: {e}")))
        .as_ref()
        .map_err(Clone::clone)
}

fn engine(options: &OcrOptions) -> Result<Arc<OarOcrEngine>, String> {
    crate::vision::pipeline::cached_ocr_engine(options).map_err(|e| format!("OCR engine: {e}"))
}

/// OCR the 1-indexed `pages` of the PDF in `bytes` at `dpi`.
pub(crate) fn ocr_pages(
    bytes: &[u8],
    pages: &[u32],
    password: Option<&str>,
    dpi: f32,
) -> Result<Vec<Page>, String> {
    // Run on a plain thread, not the caller's rayon worker: the engine installs
    // into its own pool, and a rayon worker waiting there steals other files'
    // jobs, which would then block on OCR_TURN held by that same thread.
    // The work itself runs in a pool of its own, so it never waits on the global
    // pool's workers, which may all be blocked here on other files.
    std::thread::scope(|s| {
        s.spawn(|| ocr_pool().install(|| ocr_pages_serial(bytes, pages, password, dpi)))
            .join()
            .unwrap_or_else(|_| Err("OCR thread panicked".to_string()))
    })
}

fn ocr_pool() -> &'static rayon::ThreadPool {
    static POOL: OnceLock<rayon::ThreadPool> = OnceLock::new();
    POOL.get_or_init(|| {
        rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("ocr-{i}"))
            .build()
            .expect("OCR thread pool")
    })
}

fn ocr_pages_serial(
    bytes: &[u8],
    pages: &[u32],
    password: Option<&str>,
    dpi: f32,
) -> Result<Vec<Page>, String> {
    // One document's OCR at a time: the engine runs its own worker pool, and
    // concurrent documents would each hold a batch of page bitmaps on top.
    static OCR_TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _turn = OCR_TURN.lock().unwrap_or_else(|e| e.into_inner());
    let ocr_options = OcrOptions::new().mode(OcrMode::Force);
    let engine = engine(&ocr_options)?;
    let renderer = renderer()?;
    let render = RenderOptions::new()
        .dpi(dpi)
        .pixel_format(RenderPixelFormat::Rgb8);
    let mut out = Vec::with_capacity(pages.len());
    for batch in pages.chunks(BATCH_PAGES) {
        let run = run_ocr_pages(
            renderer,
            &*engine,
            bytes,
            batch,
            password,
            &render,
            &ocr_options,
        )
        .map_err(|e| format!("OCR: {e}"))?;
        for routed in run.pages {
            let r = &routed.rendered;
            let (sx, sy) = (
                r.page_width() / r.width().max(1) as f32,
                r.page_height() / r.height().max(1) as f32,
            );
            let items = routed
                .ocr
                .spans
                .into_iter()
                .filter(|s| !s.text.trim().is_empty())
                .map(|s| {
                    let xs = s.polygon.points.map(|p| p.x);
                    let ys = s.polygon.points.map(|p| p.y);
                    let (x0, x1) = (
                        xs.iter().cloned().fold(f32::MAX, f32::min),
                        xs.iter().cloned().fold(f32::MIN, f32::max),
                    );
                    let (y0, y1) = (
                        ys.iter().cloned().fold(f32::MAX, f32::min),
                        ys.iter().cloned().fold(f32::MIN, f32::max),
                    );
                    let rotation = s.orientation_degrees.unwrap_or(0.0);
                    let across =
                        if (rotation - 90.0).abs() < 45.0 || (rotation - 270.0).abs() < 45.0 {
                            (x1 - x0) * sx
                        } else {
                            (y1 - y0) * sy
                        };
                    Item {
                        text: s.text,
                        x: x0 * sx,
                        y: y0 * sy,
                        width: (x1 - x0) * sx,
                        height: (y1 - y0) * sy,
                        rotation,
                        font_size: Some(across.max(1.0)),
                        confidence: Some(s.confidence),
                        ..Item::default()
                    }
                })
                .collect();
            out.push(Page {
                page_number: r.page() as usize,
                page_width: r.page_width(),
                page_height: r.page_height(),
                text_items: items,
            });
        }
    }
    Ok(out)
}
