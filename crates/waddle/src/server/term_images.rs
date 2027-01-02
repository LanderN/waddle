//! Kitty graphics in terminal panes: the PNG decoder `ghostty-vt` stores images with, the
//! placements a frame carries, and which images each client already has, so a client gets an
//! image's pixels once.

use std::collections::{HashMap, HashSet};

use base64::Engine as _;
use ghostty_vt::Terminal;
use ghostty_vt::alloc::{Allocator, Bytes};
use ghostty_vt::kitty::graphics::{
    Compression, DecodePng, DecodedImage, ImageFormat, PlacementIterator, set_png_decoder,
};
use ghostty_vt::render::{ImageIterator, ImageLayer, Snapshot};
use waddle_protocol::terminal::{TermImageLayer, TermImagePlacement};
use waddle_protocol::wire::ServerMsg;

use super::terminals::{ClientSink, StreamKey};

/// The cell size the server's terminals lay images out in; clients scale it to theirs.
pub const CELL: (u32, u32) = (8, 16);

/// Ghostty's default image storage limit; libghostty's own 10 MB holds only two 1024 px images.
pub const STORAGE_LIMIT: u64 = 320_000_000;

/// Lets the calling thread's terminals take PNG images.
pub fn install_png_decoder() {
    set_png_decoder(Some(Box::new(PngToRgba))).ok();
}

/// Decodes any PNG into the 8-bit RGBA ghostty-vt stores (its own decoder leaves grayscale as
/// gray+alpha).
struct PngToRgba;

impl DecodePng for PngToRgba {
    fn decode_png(&mut self, alloc: &Allocator, data: &[u8]) -> Option<DecodedImage> {
        let mut decoder = png::Decoder::new(std::io::Cursor::new(data));
        decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA);
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        let px = &buf[..info.buffer_size()];
        let rgba: Vec<u8> = match info.color_type {
            png::ColorType::Rgba => px.to_vec(),
            png::ColorType::Rgb => px.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
            png::ColorType::GrayscaleAlpha => px.chunks(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
            png::ColorType::Grayscale => px.iter().flat_map(|g| [*g, *g, *g, 255]).collect(),
            png::ColorType::Indexed => return None,
        };
        let mut bytes = Bytes::new_with_alloc(alloc, rgba.len()).ok()?;
        bytes.copy_from_slice(&rgba);
        Some(DecodedImage { width: info.width, height: info.height, data: bytes })
    }
}

/// A placement in the viewport with the kitty image id its pixels are stored under.
pub struct Placed {
    pub kitty_id: u32,
    z: i32,
    pub placement: TermImagePlacement,
}

/// The kitty placements of `snap`'s viewport, in drawing order.
pub fn placements(it: &mut ImageIterator, snap: &Snapshot<'_>) -> Vec<Placed> {
    let Ok(mut iter) = it.update(snap) else { return Vec::new() };
    let mut out = Vec::new();
    while let Some(Ok(p)) = iter.next() {
        let (cw, ch) = (CELL.0 as f32, CELL.1 as f32);
        let layer = match p.layer {
            ImageLayer::BelowBackground => TermImageLayer::BelowBackground,
            ImageLayer::BelowText => TermImageLayer::BelowText,
            ImageLayer::AboveText => TermImageLayer::AboveText,
        };
        out.push(Placed {
            kitty_id: p.image_id,
            z: p.z,
            placement: TermImagePlacement {
                image: p.image_generation,
                layer,
                x: p.viewport_col as f32 + p.cell_offset_x as f32 / cw,
                y: p.viewport_row as f32 + p.cell_offset_y as f32 / ch,
                width: p.pixel_width as f32 / cw,
                height: p.pixel_height as f32 / ch,
                source: [p.source_x, p.source_y, p.source_width, p.source_height],
            },
        });
    }
    out.sort_by_key(|p| (p.placement.layer, p.z));
    out
}

/// The images each client has been sent, by `TermImage` id (the image's generation).
#[derive(Default)]
pub struct ClientImages {
    sent: HashMap<StreamKey, HashSet<u64>>,
    /// The image storage's generation when `forget` last looked.
    storage: u64,
    /// The placements of the last frame sent to every client.
    last: Vec<TermImagePlacement>,
}

impl ClientImages {
    /// A client that (re)subscribes has no images yet.
    pub fn reset(&mut self, client: StreamKey) {
        self.sent.remove(&client);
    }

    /// Sends the clients a frame goes to (`only` one, or all `subscribers`) the images it places
    /// that they lack. Returns the frame's placements, `None` when unchanged as rows are, and the
    /// image ids clients can drop.
    pub fn frame(
        &mut self,
        term: &Terminal,
        address: &str,
        placed: Vec<Placed>,
        subscribers: &HashMap<StreamKey, ClientSink>,
        only: Option<StreamKey>,
        full: bool,
    ) -> (Option<Vec<TermImagePlacement>>, Vec<u64>) {
        let forget = self.forget(term, subscribers);
        match only.and_then(|c| subscribers.get_key_value(&c)) {
            Some((c, sink)) => self.send_missing(term, address, &placed, &HashMap::from([(*c, sink.clone())])),
            None => self.send_missing(term, address, &placed, subscribers),
        }
        let placements: Vec<TermImagePlacement> = placed.into_iter().map(|p| p.placement).collect();
        let changed = full || only.is_some() || placements != self.last;
        let out = changed.then(|| placements.clone());
        if only.is_none() {
            self.last = placements;
        }
        (out, forget)
    }

    /// Sends each of `targets` the images in `placed` it doesn't have yet.
    fn send_missing(&mut self, term: &Terminal, address: &str, placed: &[Placed], targets: &HashMap<StreamKey, ClientSink>) {
        let mut encoded: HashMap<u64, Option<String>> = HashMap::new();
        for (client, sink) in targets {
            let sent = self.sent.entry(*client).or_default();
            for p in placed {
                let id = p.placement.image;
                if sent.contains(&id) { continue }
                let png = encoded.entry(id).or_insert_with(|| image_png(term, p.kitty_id, id));
                if let Some(png) = png
                    && sink.send(ServerMsg::TermImage { address: address.to_string(), id, png: png.clone() }).is_ok()
                {
                    sent.insert(id);
                }
            }
        }
    }

    /// The images sent to some client that the terminal no longer stores; stops tracking them.
    fn forget(&mut self, term: &Terminal, clients: &HashMap<StreamKey, ClientSink>) -> Vec<u64> {
        self.sent.retain(|c, _| clients.contains_key(c));
        let Ok(graphics) = term.kitty_graphics() else { return Vec::new() };
        let generation = graphics.generation().unwrap_or(0);
        if generation == self.storage { return Vec::new() }
        self.storage = generation;
        let mut live = HashSet::new();
        if let Ok(mut it) = PlacementIterator::new()
            && let Ok(mut iter) = it.update(&graphics)
        {
            while let Some(p) = iter.next() {
                if let Some(image) = p.image_id().ok().and_then(|id| graphics.image(id))
                    && let Ok(g) = image.generation()
                {
                    live.insert(g);
                }
            }
        }
        let mut gone = HashSet::new();
        for sent in self.sent.values_mut() {
            sent.retain(|id| live.contains(id) || { gone.insert(*id); false });
        }
        gone.into_iter().collect()
    }
}

/// The stored image `kitty_id` as base64 PNG, if its pixels are still those of `generation`.
fn image_png(term: &Terminal, kitty_id: u32, generation: u64) -> Option<String> {
    let graphics = term.kitty_graphics().ok()?;
    let image = graphics.image(kitty_id)?;
    if image.generation().ok()? != generation || image.compression().ok()? != Compression::None {
        return None;
    }
    let (w, h) = (image.width().ok()?, image.height().ok()?);
    let (color, bpp) = match image.format().ok()? {
        ImageFormat::Rgb => (png::ColorType::Rgb, 3),
        // Stored PNGs are decoded to RGBA.
        ImageFormat::Rgba | ImageFormat::Png => (png::ColorType::Rgba, 4),
        ImageFormat::GrayAlpha => (png::ColorType::GrayscaleAlpha, 2),
        ImageFormat::Gray => (png::ColorType::Grayscale, 1),
        _ => return None,
    };
    let data = image.data().ok()?;
    let len = w as usize * h as usize * bpp;
    if w == 0 || h == 0 || data.len() < len { return None }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(color);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(png::Compression::Fast);
    let mut writer = encoder.write_header().ok()?;
    writer.write_image_data(&data[..len]).ok()?;
    writer.finish().ok()?;
    Some(base64::engine::general_purpose::STANDARD.encode(out))
}
