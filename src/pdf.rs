//! Páginas de un PDF como imágenes, para la vista previa de adjuntos
//! (docs/personalizacion.md#vista-previa-de-adjuntos). Los ficheros los sube cualquiera con acceso
//! a la tarjeta: se pintan con `hayro`, en Rust y sin código `unsafe`, en su propio hilo, y un
//! fichero que lo haga fallar solo se queda sin vista previa. No ejecuta scripts ni sigue enlaces.

use std::panic::{AssertUnwindSafe, catch_unwind};

use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};

/// Más páginas no se pintan: el documento completo se abre en su aplicación.
pub const MAX_PAGES: usize = 100;

/// Lado máximo de una página en píxeles (una página enorme no agota la memoria).
const MAX_SIDE: f32 = 4096.0;

/// Píxeles que suman, como mucho, todas las páginas pintadas (512 MiB en RGBA): todas se quedan
/// en memoria mientras la vista previa está abierta, y un documento largo en una pantalla de alta
/// densidad pasaría de 1 GB. Por encima, las páginas se pintan con menos detalle.
const MAX_PIXELS: f64 = 128.0 * 1024.0 * 1024.0;

pub struct PageImage {
    pub width: i32,
    pub height: i32,
    /// RGBA de 8 bits con alfa premultiplicado, sin relleno entre filas.
    pub pixels: Vec<u8>,
}

pub enum PdfEvent {
    /// Tamaño de cada página que se va a pintar y cuántas tiene el documento.
    Opened {
        sizes: Vec<(f32, f32)>,
        total: usize,
    },
    Page(usize, PageImage),
    /// No es un PDF válido, está protegido con contraseña o no se puede pintar.
    Failed,
}

/// Pinta las páginas a `width` píxeles de ancho, de la primera a la última. Al soltar el receptor
/// (se cierra la vista previa), deja de pintar.
pub fn render(bytes: Vec<u8>, width: f32) -> async_channel::Receiver<PdfEvent> {
    let (sender, receiver) = async_channel::bounded(2);
    let failed = sender.clone();
    std::thread::Builder::new()
        .name("aediles-pdf".into())
        // Los objetos anidados de un PDF se recorren de forma recursiva
        .stack_size(16 * 1024 * 1024)
        .spawn(move || {
            let done = catch_unwind(AssertUnwindSafe(|| render_pages(bytes, width, &sender)));
            if !matches!(done, Ok(true)) {
                let _ = failed.send_blocking(PdfEvent::Failed);
            }
        })
        .ok();
    receiver
}

/// `false` si no se puede abrir.
fn render_pages(bytes: Vec<u8>, width: f32, sender: &async_channel::Sender<PdfEvent>) -> bool {
    let Ok(pdf) = Pdf::new(bytes) else { return false };
    let pages = pdf.pages();
    let total = pages.len();
    if total == 0 {
        return false;
    }
    let sizes: Vec<(f32, f32)> = pages.iter().take(MAX_PAGES).map(hayro_page_size).collect();
    if sender.send_blocking(PdfEvent::Opened { sizes: sizes.clone(), total }).is_err() {
        return true;
    }
    let cache = RenderCache::new();
    let detail = detail_for(&sizes, width);
    for (index, page) in pages.iter().take(MAX_PAGES).enumerate() {
        let scale = scale_for(sizes[index], width) * detail;
        let settings = PixmapSettings { x_scale: scale, y_scale: scale, bg_color: WHITE };
        let pixmap =
            hayro::render(page, &cache, &InterpreterSettings::default(), &RenderSettings::default(), &settings);
        let image = PageImage {
            width: i32::from(pixmap.width()),
            height: i32::from(pixmap.height()),
            pixels: pixmap.data_as_u8_slice().to_vec(),
        };
        if sender.send_blocking(PdfEvent::Page(index, image)).is_err() {
            return true;
        }
    }
    true
}

fn hayro_page_size(page: &hayro::hayro_syntax::page::Page<'_>) -> (f32, f32) {
    page.render_dimensions()
}

/// Escala para que la página mida `width` de ancho sin pasar del lado máximo.
fn scale_for((page_width, page_height): (f32, f32), width: f32) -> f32 {
    (width / page_width.max(1.0)).min(MAX_SIDE / page_width.max(page_height).max(1.0))
}

/// Cuánto hay que reducir la escala de todas las páginas para no pasar de `MAX_PIXELS` (1 si caben).
fn detail_for(sizes: &[(f32, f32)], width: f32) -> f32 {
    let pixels = |size: &(f32, f32)| {
        let scale = f64::from(scale_for(*size, width));
        f64::from(size.0) * scale * f64::from(size.1) * scale
    };
    let total: f64 = sizes.iter().map(pixels).sum();
    if total > MAX_PIXELS { (MAX_PIXELS / total).sqrt() as f32 } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// PDF mínimo con un rectángulo azul en la mitad de abajo de una página de 200 × 100.
    fn sample() -> Vec<u8> {
        let content = "0 0 1 rg 0 0 200 50 re f";
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_owned(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_owned(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R >>".to_owned(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        ];
        let mut out = "%PDF-1.4\n".to_owned();
        let mut offsets = Vec::new();
        for (index, object) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
        }
        let start = out.len();
        out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
        for offset in offsets {
            out.push_str(&format!("{offset:010} 00000 n \n"));
        }
        out.push_str(&format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{start}\n%%EOF", objects.len() + 1));
        out.into_bytes()
    }

    #[test]
    fn renders_each_page_at_the_requested_width() {
        let events = render(sample(), 400.0);
        let Ok(PdfEvent::Opened { sizes, total }) = events.recv_blocking() else { panic!("no se abre") };
        assert_eq!((sizes, total), (vec![(200.0, 100.0)], 1));
        let Ok(PdfEvent::Page(0, page)) = events.recv_blocking() else { panic!("no se pinta") };
        assert_eq!((page.width, page.height, page.pixels.len()), (400, 200, 400 * 200 * 4));
        let pixel = |x: usize, y: usize| page.pixels[(y * 400 + x) * 4..][..4].to_vec();
        assert_eq!((pixel(200, 20), pixel(200, 180)), (vec![255, 255, 255, 255], vec![0, 0, 255, 255]));
        assert!(events.recv_blocking().is_err());
    }

    #[test]
    fn rejects_what_is_not_a_pdf() {
        for bytes in [&b""[..], b"hola", b"%PDF-1.4\nbasura"] {
            assert!(matches!(render(bytes.to_vec(), 100.0).recv_blocking(), Ok(PdfEvent::Failed)));
        }
    }

    #[test]
    fn limits_the_pixels_of_long_documents() {
        let a4 = (595.0, 842.0);
        // Un documento corto, o uno largo a escala 1, se pinta con todo su detalle
        assert!((detail_for(&[a4; 10], 1560.0) - 1.0).abs() < f32::EPSILON);
        assert!((detail_for(&[a4; MAX_PAGES], 780.0) - 1.0).abs() < f32::EPSILON);
        // Cien páginas en una pantalla de alta densidad: menos detalle, sin pasar del límite
        let detail = detail_for(&[a4; MAX_PAGES], 1560.0);
        assert!(detail < 1.0 && detail > 0.5);
        let scale = f64::from(scale_for(a4, 1560.0) * detail);
        assert!(595.0 * scale * 842.0 * scale * 100.0 <= MAX_PIXELS * 1.001);
    }

    #[test]
    fn limits_huge_pages() {
        assert!((scale_for((200.0, 100.0), 400.0) - 2.0).abs() < f32::EPSILON);
        assert!(scale_for((200.0, 100_000.0), 400.0) * 100_000.0 <= MAX_SIDE + 1.0);
    }
}
