//! Image preview tabs (Sublime 4): an image file opens as a picture, read-only, with no buffer
//! text, language server or diff. The tab is still an `Editor`, so closing, moving between
//! groups, the session and Goto Anything treat it like any other.

use crate::buffer::Buffer;
use crate::editor::{Editor, ui};
use gpui::{
    AnyElement, App, Context, FocusHandle, ImgResourceLoader, MouseButton, ObjectFit, Resource,
    SMOOTH_SVG_SCALE_FACTOR, SharedString, StyledImage, Task, Window, div, img, prelude::*, px,
};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Extensions shown as images, all of which gpui decodes.
pub const EXTENSIONS: &[&str] = &["png", "jpg", "jpeg", "gif", "bmp", "webp", "ico", "svg"];

/// Files bigger than this aren't read (gpui's own limit for a local image).
pub const MAX_BYTES: u64 = 128 << 20;
/// Widest or tallest image shown: the GPU texture limit.
pub const MAX_SIDE: u32 = 16384;
/// Most pixels decoded, all frames of an animation together (384 MB as RGBA). The GIF and
/// WebP decoders gpui uses have no memory limit of their own.
pub const MAX_PIXELS: u64 = 96 << 20;

pub fn is_image(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

fn le16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as u32)
}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?) as u32)
}

fn le32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn le24(b: &[u8], at: usize) -> Option<u32> {
    le32(&[b.get(at..at + 3)?, &[0]].concat(), 0)
}

/// Width, height and frame count from the header of a PNG, GIF, BMP, JPEG, WebP or ICO file;
/// None if it isn't one or is cut short.
pub fn header(b: &[u8]) -> Option<(u32, u32, u32)> {
    if b.starts_with(b"\x89PNG\r\n\x1a\n") && b.get(12..16)? == b"IHDR" {
        Some((be32(b, 16)?, be32(b, 20)?, 1))
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        let (w, h, frames) = gif_frames(b)?;
        Some((w.max(le16(b, 6)?), h.max(le16(b, 8)?), frames))
    } else if b.starts_with(b"BM") {
        match le32(b, 14)? {
            12 => Some((le16(b, 18)?, le16(b, 20)?, 1)),
            _ => Some((le32(b, 18)?, (le32(b, 22)? as i32).unsigned_abs(), 1)),
        }
    } else if b.starts_with(&[0xff, 0xd8]) {
        jpeg(b)
    } else if b.starts_with(b"RIFF") && b.get(8..12)? == b"WEBP" {
        webp(b)
    } else if b.starts_with(&[0, 0, 1, 0]) {
        // Each entry's width and height are a byte each, 0 meaning 256.
        let side = |v: u8| if v == 0 { 256 } else { v as u32 };
        let n = (le16(b, 4)? as usize).min(b.len().saturating_sub(6) / 16);
        let sizes = (0..n).map(|i| (side(b[6 + 16 * i]), side(b[7 + 16 * i])));
        let (w, h) = sizes.max_by_key(|&(w, h)| w * h)?;
        Some((w, h, 1))
    } else {
        None
    }
}

/// The largest frame and the frame count in a GIF's block stream; None if it ends early.
fn gif_frames(b: &[u8]) -> Option<(u32, u32, u32)> {
    let table = |flags: u8| {
        if flags & 0x80 != 0 {
            3 << ((flags & 7) + 1)
        } else {
            0
        }
    };
    let skip_blocks = |mut p: usize| -> Option<usize> {
        loop {
            let n = *b.get(p)? as usize;
            p += 1 + n;
            if n == 0 {
                return Some(p);
            }
        }
    };
    let (mut p, mut frames, mut w, mut h) = (13 + table(*b.get(10)?), 0, 0, 0);
    loop {
        match *b.get(p)? {
            0x21 => p = skip_blocks(p + 2)?,
            0x2c => {
                frames += 1;
                (w, h) = (w.max(le16(b, p + 5)?), h.max(le16(b, p + 7)?));
                p = skip_blocks(p + 11 + table(*b.get(p + 9)?))?;
            }
            0x3b => return Some((w, h, frames.max(1))),
            _ => return None,
        }
    }
}

fn jpeg(b: &[u8]) -> Option<(u32, u32, u32)> {
    let mut p = 2;
    loop {
        if *b.get(p)? != 0xff {
            return None;
        }
        let m = *b.get(p + 1)?;
        match m {
            0xff => p += 1,
            0xd0..=0xd8 | 0x01 => p += 2,
            0xc0..=0xcf if !matches!(m, 0xc4 | 0xc8 | 0xcc) => {
                return Some((be16(b, p + 7)?, be16(b, p + 5)?, 1));
            }
            _ => p += 2 + be16(b, p + 2)? as usize,
        }
    }
}

fn webp(b: &[u8]) -> Option<(u32, u32, u32)> {
    let (mut p, mut size, mut frames) = (12, None, 0);
    while let (Some(id), Some(n)) = (b.get(p..p + 4), le32(b, p + 4)) {
        let d = p + 8;
        match id {
            b"VP8 " if size.is_none() => {
                size = Some((le16(b, d + 6)? & 0x3fff, le16(b, d + 8)? & 0x3fff))
            }
            b"VP8L" if size.is_none() => {
                let bits = le32(b, d + 1)?;
                size = Some(((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1));
            }
            b"VP8X" => size = Some((le24(b, d + 4)? + 1, le24(b, d + 7)? + 1)),
            b"ANMF" => frames += 1,
            _ => {}
        }
        p = d + n as usize + (n as usize & 1);
    }
    size.map(|(w, h)| (w, h, frames.max(1)))
}

/// Whether `bytes` may be handed to the decoder: Ok with its size if the header gives one
/// (an SVG's comes from rendering it), Err if it can't be read or is too big.
pub fn check(bytes: &[u8], svg: bool) -> Result<Option<(u32, u32)>, ()> {
    if svg {
        return Ok(None);
    }
    let (w, h, frames) = header(bytes).ok_or(())?;
    let pixels = w as u64 * h as u64 * frames as u64;
    match w > 0 && h > 0 && w.max(h) <= MAX_SIDE && pixels <= MAX_PIXELS {
        true => Ok(Some((w, h))),
        false => Err(()),
    }
}

/// A file size for the status bar: "812 bytes", "4.2 KB", "1.5 MB".
pub fn human_size(n: u64) -> String {
    match n {
        0..1024 => format!("{n} bytes"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.),
    }
}

/// What a tab shows when the image can't be: corrupt, too big or unreadable.
const CANT: &str = "Can't show this image";

/// The file size, and `check` of the file (Err if it couldn't be read).
type Loaded = (u64, Result<Option<(u32, u32)>, ()>);

/// An image tab: its file, and what reading it found.
pub struct ImageView {
    pub path: PathBuf,
    /// None while the file is being read.
    loaded: Option<Loaded>,
    _load: Task<()>,
}

impl ImageView {
    /// Reads and checks the file off the UI thread; the editor redraws when it's done. gpui
    /// then decodes it, also off the UI thread.
    pub fn new(path: PathBuf, cx: &mut Context<Editor>) -> Self {
        // An image opened again shows the file as it is now, not an earlier decode.
        cx.remove_asset::<ImgResourceLoader>(&resource(&path));
        let p = path.clone();
        let read = cx.background_spawn(async move { read(&p) });
        let task = cx.spawn(async move |this, cx| {
            let got = read.await;
            this.update(cx, |ed, cx| {
                if let Some(v) = ed.image.as_mut() {
                    v.loaded = Some(got);
                }
                cx.notify();
            })
            .ok();
        });
        Self {
            path,
            loaded: None,
            _load: task,
        }
    }
}

/// What `Buffer::open` gives for an image: no text, only the path, which the editor takes.
/// An error if the file is gone, so a session tab for it is dropped as a text file's is.
pub fn stub(path: &Path) -> io::Result<Buffer> {
    std::fs::metadata(path)?;
    let mut b = Buffer::default();
    b.path = Some(path.to_path_buf());
    Ok(b)
}

fn resource(path: &Path) -> Resource {
    Resource::Path(Arc::from(path))
}

fn is_svg(path: &Path) -> bool {
    path.extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("svg"))
}

fn read(path: &Path) -> Loaded {
    let svg = is_svg(path);
    match std::fs::metadata(path) {
        Ok(m) if m.is_file() && m.len() <= MAX_BYTES => {
            let ok = std::fs::read(path)
                .map_err(drop)
                .and_then(|b| check(&b, svg));
            (m.len(), ok)
        }
        Ok(m) => (m.len(), Err(())),
        Err(_) => (0, Err(())),
    }
}

/// The tab: the image centred, scaled down to fit but never up, over a status bar with its
/// size in pixels and on disk.
pub fn render(
    view: &ImageView,
    focus: &FocusHandle,
    bare: bool,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let decoded = match &view.loaded {
        Some((_, Ok(_))) => window.use_asset::<ImgResourceLoader>(&resource(&view.path), cx),
        _ => None,
    };
    let note = |s: &'static str| div().text_color(ui(|u| u.dim)).child(s).into_any_element();
    let (body, dims) = match (&view.loaded, decoded) {
        (Some((_, Ok(_))), Some(Ok(image))) => {
            let s = image.size(0);
            // gpui renders an SVG at twice its size, for smooth scaling.
            let scale = if is_svg(&view.path) {
                SMOOTH_SVG_SCALE_FACTOR
            } else {
                1.
            };
            let (w, h) = (
                s.width.0.max(0) as f32 / scale,
                s.height.0.max(0) as f32 / scale,
            );
            if w < 1. || h < 1. || w.max(h) > MAX_SIDE as f32 {
                (note(CANT), None)
            } else {
                // A box of the image's own size, shrunk to fit; the image scales down into it.
                let pic = img(image).size_full().object_fit(ObjectFit::ScaleDown);
                let fit = div().w(px(w)).h(px(h)).max_w_full().max_h_full().child(pic);
                (fit.into_any_element(), Some((w as u32, h as u32)))
            }
        }
        (None, _) | (Some((_, Ok(_))), None) => (note("Loading\u{2026}"), None),
        _ => (note(CANT), None),
    };
    let left: SharedString = dims
        .map_or(String::new(), |(w, h)| format!("{w} \u{00D7} {h}"))
        .into();
    let right: SharedString = (view.loaded.as_ref())
        .map_or(String::new(), |(n, _)| human_size(*n))
        .into();
    let refocus = focus.clone();
    div()
        .key_context("ImageView")
        .track_focus(focus)
        .size_full()
        .flex()
        .flex_col()
        .bg(ui(|u| u.bg))
        .text_color(ui(|u| u.fg))
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            window.focus(&refocus, cx)
        })
        .child(
            div()
                .flex_1()
                .min_h_0()
                .p(px(8.))
                .flex()
                .items_center()
                .justify_center()
                .child(body),
        )
        .child(
            div()
                .flex()
                .when(bare, |d| d.hidden())
                .justify_between()
                .px_3()
                .h(px(24.))
                .bg(ui(|u| u.chrome))
                .text_size(px(12.))
                .line_height(px(24.))
                .text_color(ui(|u| u.dim))
                .child(left)
                .child(right),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut v = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        v.extend(w.to_be_bytes());
        v.extend(h.to_be_bytes());
        v.extend([8, 6, 0, 0, 0]);
        v
    }

    fn gif(w: u16, h: u16, frames: usize) -> Vec<u8> {
        let mut v = b"GIF89a".to_vec();
        v.extend(w.to_le_bytes());
        v.extend(h.to_le_bytes());
        // Global colour table of 2 entries, then a comment extension.
        v.extend([
            0x80, 0, 0, 0, 0, 0, 255, 255, 255, 0x21, 0xfe, 2, b'h', b'i', 0,
        ]);
        for _ in 0..frames {
            v.extend([0x2c, 0, 0, 0, 0]);
            v.extend(w.to_le_bytes());
            v.extend(h.to_le_bytes());
            v.extend([0, 2, 2, 0x4c, 0x01, 0]);
        }
        v.push(0x3b);
        v
    }

    fn riff(chunks: &[(&[u8; 4], Vec<u8>)]) -> Vec<u8> {
        let mut body = b"WEBP".to_vec();
        for (id, data) in chunks {
            body.extend(*id);
            body.extend((data.len() as u32).to_le_bytes());
            body.extend(data);
            if data.len() % 2 == 1 {
                body.push(0);
            }
        }
        let mut v = b"RIFF".to_vec();
        v.extend((body.len() as u32).to_le_bytes());
        v.extend(body);
        v
    }

    #[test]
    fn image_extensions_any_case() {
        assert!(is_image(Path::new("a/b.PNG")));
        assert!(is_image(Path::new("x.jpeg")));
        assert!(is_image(Path::new("x.svg")));
        assert!(!is_image(Path::new("x.rs")));
        assert!(!is_image(Path::new("png")));
        assert!(!is_image(Path::new("x.pdf")));
    }

    #[test]
    fn header_reads_png_gif_bmp_jpeg_webp_ico() {
        assert_eq!(header(&png(640, 480)), Some((640, 480, 1)));
        assert_eq!(header(&gif(3, 2, 1)), Some((3, 2, 1)));
        assert_eq!(header(&gif(3, 2, 4)), Some((3, 2, 4)));
        let mut bmp = b"BM".to_vec();
        bmp.extend([0; 12]);
        bmp.extend(40u32.to_le_bytes());
        bmp.extend(300i32.to_le_bytes());
        bmp.extend((-200i32).to_le_bytes());
        assert_eq!(header(&bmp), Some((300, 200, 1)));
        // SOI, an APP0 segment, then SOF0 with height 120 and width 160.
        let jpeg = [
            0xff, 0xd8, 0xff, 0xe0, 0, 4, 0, 0, 0xff, 0xc0, 0, 11, 8, 0, 120, 0, 160, 3,
        ];
        assert_eq!(header(&jpeg), Some((160, 120, 1)));
        let vp8x = riff(&[
            (b"VP8X", vec![2, 0, 0, 0, 99, 0, 0, 49, 0, 0]),
            (b"ANMF", vec![0; 16]),
            (b"ANMF", vec![0; 16]),
        ]);
        assert_eq!(header(&vp8x), Some((100, 50, 2)));
        // VP8L: signature, then 14-bit width-1 and height-1.
        let bits: u32 = 9 | (4 << 14);
        let mut l = vec![0x2f];
        l.extend(bits.to_le_bytes());
        assert_eq!(header(&riff(&[(b"VP8L", l)])), Some((10, 5, 1)));
        let ico = [
            0, 0, 1, 0, 2, 0, 16, 16, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(header(&ico[..22]), Some((16, 16, 1)));
        let mut big = ico.to_vec();
        big.extend([0; 16]);
        big[22] = 0;
        big[23] = 0;
        assert_eq!(header(&big), Some((256, 256, 1)));
    }

    #[test]
    fn header_rejects_text_empty_and_cut_short_files() {
        assert_eq!(header(b""), None);
        assert_eq!(header(b"fn main() {}"), None);
        assert_eq!(header(&png(1, 1)[..20]), None);
        assert_eq!(header(&[0xff, 0xd8, 0xff, 0xe0, 0, 4]), None);
        assert_eq!(header(b"GIF89a\x01"), None);
    }

    #[test]
    fn check_refuses_corrupt_empty_and_huge_images() {
        assert_eq!(check(&png(640, 480), false), Ok(Some((640, 480))));
        assert_eq!(check(b"not an image", false), Err(()));
        assert_eq!(check(&png(0, 10), false), Err(()));
        assert_eq!(check(&png(30_000, 30_000), false), Err(()));
        assert_eq!(check(&png(16_385, 1), false), Err(()));
        assert_eq!(check(&gif(6000, 6000, 4), false), Err(()));
        assert_eq!(check(&gif(500, 500, 4), false), Ok(Some((500, 500))));
        assert_eq!(check(b"<svg/>", true), Ok(None));
    }

    #[test]
    fn sizes_read_like_a_file_manager() {
        assert_eq!(human_size(812), "812 bytes");
        assert_eq!(human_size(4300), "4.2 KB");
        assert_eq!(human_size(1_572_864), "1.5 MB");
    }
}
