//! Glyphs that programs register with the Glyph Protocol, to draw in place of a font's. Section
//! numbers are those of <https://github.com/raphamorim/rio/blob/main/specs/glyph-protocol.md>.

use std::ops::RangeInclusive;
use std::str::FromStr;

use base64::Engine;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig};
use rune_svg::{CompiledSvg, RenderOptions, SvgOptions, Transform};

use crate::GlyphKind;
use crate::vg::{self, Colour, Kind, Layer, Paint, Scanner, ViewBox};

/// The codepoints a program may register, which no font or convention assigns (§4).
pub const REGISTRATION_BLOCK: RangeInclusive<char> = '\u{100000}'..='\u{1003FF}';

/// The payload formats accepted, by the names that programs are told.
pub const FORMATS: [&str; 2] = ["vg", "glyf"];

const MAX_PAYLOAD: usize = 32 * 1024;
/// 64 KiB at the 12 bytes that a decoded point is counted as (§8.2).
const MAX_POINTS: usize = 64 * 1024 / 12;

/// Padding is optional, as nothing in the protocol asks for it.
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Why a registration is refused (§6.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    OutOfNamespace,
    CompositeUnsupported,
    HintingUnsupported,
    UnsupportedFormat,
    MalformedPayload,
    PayloadTooLarge,
    OutlineTooLarge,
}

impl Rejection {
    pub fn reason(self) -> &'static str {
        match self {
            Self::OutOfNamespace => "out_of_namespace",
            Self::CompositeUnsupported => "composite_unsupported",
            Self::HintingUnsupported => "hinting_unsupported",
            Self::UnsupportedFormat => "unsupported_format",
            Self::MalformedPayload => "malformed_payload",
            Self::PayloadTooLarge => "payload_too_large",
            Self::OutlineTooLarge => "outline_too_large",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Fit {
    Height,
    Advance,
    Contain,
    Cover,
    Stretch,
}

/// Where the extent sits in its span, from the left or the top.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Align {
    Start,
    Center,
    End,
    /// Zero on the text's baseline.
    Baseline,
}

/// How the glyph's extent is placed in its cells, with `y` pointing down.
#[derive(Debug, PartialEq)]
struct Placement {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    fit: Fit,
    align: (Align, Align),
    /// Insets as fractions of the span: top, right, bottom, left.
    pad: [f32; 4],
    /// The em that caps the scale of an outline whose extent the program didn't give.
    em: Option<f32>,
}

impl Placement {
    /// The part of the glyph's coordinates that a span of pixels shows, as an SVG viewBox. It has no
    /// size, or no finite one, if the glyph has none to scale.
    fn view(&self, (width, height): (f32, f32), baseline: f32) -> [f32; 4] {
        let [top, right, bottom, left] = self.pad;
        let inner_width = width * (1.0 - left - right);
        let inner_height = height * (1.0 - top - bottom);
        let across = inner_width / self.width;
        let down = inner_height / self.height;
        let (scale_x, scale_y) = match self.fit {
            Fit::Height => (down, down),
            Fit::Advance => (across, across),
            Fit::Contain => {
                let cap = self
                    .em
                    .map_or(f32::INFINITY, |em| inner_width.min(inner_height) / em);
                let scale = across.min(down).min(cap);
                (scale, scale)
            }
            Fit::Cover => (across.max(down), across.max(down)),
            Fit::Stretch => (across, down),
        };
        // Where the span starts, in the glyph's coordinates.
        let start = |align, origin: f32, extent: f32, inset: f32, inner: f32, scale: f32| {
            let room = inner / scale - extent;
            let before = inset / scale;
            match align {
                Align::Start => origin - before,
                Align::Center => origin - before - room / 2.0,
                Align::End => origin - before - room,
                Align::Baseline => -baseline / scale,
            }
        };
        let (align_x, align_y) = self.align;
        [
            start(
                align_x,
                self.x,
                self.width,
                left * width,
                inner_width,
                scale_x,
            ),
            start(
                align_y,
                self.y,
                self.height,
                top * height,
                inner_height,
                scale_y,
            ),
            width / scale_x,
            height / scale_y,
        ]
    }
}

/// The value of a registration's key, as the program wrote it.
type Keys<'a> = &'a dyn Fn(&str) -> Option<&'a str>;

/// A key's value parsed, or `default` where the program left the key out.
fn key<T: FromStr>(keys: Keys<'_>, name: &str, default: T) -> Result<T, Rejection> {
    keys(name).map_or(Ok(default), |value| {
        value.parse().map_err(|_| Rejection::MalformedPayload)
    })
}

/// A pair of alignments as `<h>,<v>`, each `start`, `center` or `end`; `baseline` is the caller's.
fn align_pair(value: &str) -> Option<(Align, &str)> {
    let (horizontal, vertical) = value.split_once(',')?;
    Some((align(horizontal)?, vertical))
}

fn align(value: &str) -> Option<Align> {
    match value {
        "start" => Some(Align::Start),
        "center" => Some(Align::Center),
        "end" => Some(Align::End),
        _ => None,
    }
}

/// How a glyph uses the cell's foreground.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Colouring {
    /// Every colour is the foreground, which then tints the glyph as it does text.
    Foreground,
    Mixed,
    Fixed,
}

/// A registered glyph, parsed and ready to draw at any size.
#[derive(Debug, PartialEq)]
pub struct Glyph {
    /// The cells it is drawn across when the one after it is blank: one or two.
    pub width: u32,
    placement: Placement,
    colouring: Colouring,
    /// SVG elements, with the foreground as `currentColor`.
    elements: String,
}

impl Glyph {
    /// Problems are reported in the order that §6.2 gives, after the codepoint's.
    pub fn parse(keys: Keys<'_>, payload: &str) -> Result<Self, Rejection> {
        let format = keys("fmt").unwrap_or("glyf");
        if !FORMATS.contains(&format) {
            return Err(Rejection::UnsupportedFormat);
        }
        let width = key(keys, "width", 1)?;
        if !(1..=2).contains(&width) {
            return Err(Rejection::MalformedPayload);
        }
        let (placement, layers) = if format == "vg" {
            parse_vg(keys, payload)?
        } else {
            parse_glyf(keys, payload)?
        };
        let uses = |foreground: bool| {
            (layers.iter().filter_map(Layer::paint))
                .flat_map(Paint::colours)
                .any(|colour| matches!(colour, Colour::Foreground(_)) == foreground)
        };
        let colouring = match (uses(true), uses(false)) {
            (_, false) => Colouring::Foreground,
            (true, true) => Colouring::Mixed,
            (false, true) => Colouring::Fixed,
        };
        Ok(Self {
            width,
            placement,
            colouring,
            elements: vg::svg(&layers),
        })
    }

    /// Whether the pixels depend on the foreground, so each one needs its own bitmap.
    pub fn mixes_foreground(&self) -> bool {
        self.colouring == Colouring::Mixed
    }

    /// Draws over `out`, which is `width` by `height` clear pixels of premultiplied RGBA, with the
    /// text's baseline `baseline` pixels from the top.
    pub(crate) fn draw(
        &self,
        foreground: [u8; 3],
        (width, height): (u32, u32),
        baseline: f32,
        out: &mut [u8],
    ) -> Option<GlyphKind> {
        let (kind, [red, green, blue]) = match self.colouring {
            Colouring::Foreground => (GlyphKind::Coverage, [255; 3]),
            Colouring::Mixed | Colouring::Fixed => (GlyphKind::Color, foreground),
        };
        let view = (self.placement).view((width as f32, height as f32), baseline);
        let [x, y, across, down] = view;
        if view.iter().all(|value| value.is_finite()) && across > 0.0 && down > 0.0 {
            let svg = format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="{x} {y} {across} {down}" preserveAspectRatio="none">{}</svg>"#,
                self.elements
            );
            let options = RenderOptions {
                target_px: [width, height],
                current_color: Some([red, green, blue, 255]),
                ..RenderOptions::default()
            };
            let drawn = CompiledSvg::parse(svg.as_bytes(), &SvgOptions::default())
                .and_then(|svg| svg.render(&options))
                .ok()?;
            out.copy_from_slice(drawn.data());
        }
        Some(kind)
    }
}

type Parsed = (Placement, Vec<Layer>);

/// §8.9.
fn parse_vg(keys: Keys<'_>, payload: &str) -> Result<Parsed, Rejection> {
    const LARGEST: f32 = 1_000_000.0;
    const MAX_ASPECT: f32 = 4096.0;
    let malformed = Rejection::MalformedPayload;
    let mut view = Scanner::new(keys("vb").ok_or(malformed)?);
    let numbers = view.numbers::<4>().map_err(|_| malformed)?;
    view.end()?;
    let [x, y, width, height] = numbers;
    if numbers.iter().any(|number| number.abs() > LARGEST)
        || width <= 0.0
        || height <= 0.0
        || width.max(height) > MAX_ASPECT * width.min(height)
    {
        return Err(malformed);
    }
    let fit = match keys("fit") {
        None | Some("contain") => Fit::Contain,
        Some("cover") => Fit::Cover,
        Some("stretch") => Fit::Stretch,
        Some(_) => return Err(malformed),
    };
    let align = keys("align").map_or(Some((Align::Center, Align::Center)), |value| {
        let (horizontal, vertical) = align_pair(value)?;
        Some((horizontal, align(vertical)?))
    });
    let placement = Placement {
        x,
        y,
        width,
        height,
        fit,
        align: align.ok_or(malformed)?,
        pad: [0.0; 4],
        em: None,
    };
    if payload.len() > MAX_PAYLOAD {
        return Err(Rejection::PayloadTooLarge);
    }
    let size = if fit == Fit::Contain {
        width.max(height)
    } else {
        width.min(height)
    };
    let layers = vg::parse(
        payload,
        ViewBox {
            x,
            y,
            width,
            height,
            size,
        },
    )?;
    Ok((placement, layers))
}

/// §8.1 to §8.5, turned over so that `y` points down as in `vg`.
fn parse_glyf(keys: Keys<'_>, payload: &str) -> Result<Parsed, Rejection> {
    let malformed = Rejection::MalformedPayload;
    let em: i32 = key(keys, "upm", 1000)?;
    let advance: i32 = key(keys, "aw", em)?;
    let line: i32 = key(keys, "lh", em)?;
    let bottom: i32 = key(keys, "ymin", 0)?;
    if em <= 0 || advance <= 0 || line <= 0 {
        return Err(malformed);
    }
    let fit = match keys("size") {
        Some("height") => Fit::Height,
        Some("advance") => Fit::Advance,
        None | Some("contain") => Fit::Contain,
        Some("cover") => Fit::Cover,
        Some("stretch") => Fit::Stretch,
        Some(_) => return Err(malformed),
    };
    let align = keys("align").map_or(Some((Align::Center, Align::Center)), |value| {
        let (horizontal, vertical) = align_pair(value)?;
        let vertical = match vertical {
            "start" => Align::End,
            "end" => Align::Start,
            "baseline" => Align::Baseline,
            other => align(other)?,
        };
        Some((horizontal, vertical))
    });
    let align = align.ok_or(malformed)?;
    let mut pad = [0.0; 4];
    if let Some(value) = keys("pad") {
        let mut insets = value.split(',').map(f32::from_str);
        for side in &mut pad {
            *side = (insets.next().and_then(Result::ok))
                .filter(|inset| (0.0..=1.0).contains(inset))
                .ok_or(malformed)?;
        }
        if insets.next().is_some() {
            return Err(malformed);
        }
    }
    let [top, right, bottom_pad, left] = pad;
    if top + bottom_pad >= 1.0 || left + right >= 1.0 {
        pad = [0.0; 4];
    }

    let digits = payload.trim_end_matches('=').len();
    if digits / 4 * 3 + (digits % 4).saturating_sub(1) > MAX_PAYLOAD {
        return Err(Rejection::PayloadTooLarge);
    }
    let record = BASE64.decode(payload).map_err(|_| malformed)?;
    let points = decode_glyf(&record)?;

    let declared = ["aw", "lh", "ymin"]
        .into_iter()
        .any(|name| keys(name).is_some());
    let (x, y, width, height) = if declared {
        let top = bottom as f32 + line as f32;
        (0.0, -top, advance as f32, line as f32)
    } else {
        let bounds = |of: fn(&OutlinePoint) -> f32| {
            let values = || points.iter().flatten().map(of);
            let least = values().fold(f32::INFINITY, f32::min);
            (least, values().fold(f32::NEG_INFINITY, f32::max) - least)
        };
        let ((x, width), (y, height)) = (bounds(|point| point.x), bounds(|point| point.y));
        (x, y, width, height)
    };
    let placement = Placement {
        x,
        y,
        width,
        height,
        fit,
        align,
        pad,
        em: (!declared).then_some(em as f32),
    };
    let layer = Layer {
        kind: Kind::Fill("nonzero", Paint::Solid(Colour::Foreground(1.0))),
        matrix: Transform::IDENTITY,
        path: outline(&points),
    };
    Ok((placement, vec![layer]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct OutlinePoint {
    x: f32,
    y: f32,
    on_curve: bool,
}

/// Reads big-endian fields from the front of an OpenType record.
struct Record<'a>(&'a [u8]);

impl<'a> Record<'a> {
    fn bytes(&mut self, count: usize) -> Result<&'a [u8], Rejection> {
        let (taken, rest) = (self.0.split_at_checked(count)).ok_or(Rejection::MalformedPayload)?;
        self.0 = rest;
        Ok(taken)
    }

    fn byte(&mut self) -> Result<u8, Rejection> {
        Ok(self.bytes(1)?[0])
    }

    fn i16(&mut self) -> Result<i16, Rejection> {
        let bytes = self.bytes(2)?;
        Ok(i16::from_be_bytes([bytes[0], bytes[1]]))
    }

    /// One axis of every point, as OpenType packs it: each the distance from the one before.
    fn coordinates(&mut self, flags: &[u8], short: u8, same: u8) -> Result<Vec<f32>, Rejection> {
        let mut value = 0;
        flags
            .iter()
            .map(|flag| {
                value += match (flag & short != 0, flag & same != 0) {
                    (true, true) => i32::from(self.byte()?),
                    (true, false) => -i32::from(self.byte()?),
                    (false, true) => 0,
                    (false, false) => i32::from(self.i16()?),
                };
                Ok(value as f32)
            })
            .collect()
    }
}

/// The contours of an OpenType `glyf` table's simple glyph.
fn decode_glyf(record: &[u8]) -> Result<Vec<Vec<OutlinePoint>>, Rejection> {
    const ON_CURVE: u8 = 0x01;
    const REPEATS: u8 = 0x08;
    let malformed = Rejection::MalformedPayload;
    let mut record = Record(record);
    let contours = record.i16()?;
    let contours = usize::try_from(contours).map_err(|_| Rejection::CompositeUnsupported)?;
    // The bounds, which §8.5.1 says not to trust.
    record.bytes(8)?;
    let ends = record.bytes(contours * 2)?;
    let ends: Vec<usize> = ends
        .as_chunks::<2>()
        .0
        .iter()
        .map(|end| usize::from(u16::from_be_bytes(*end)) + 1)
        .collect();
    if ends.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(malformed);
    }
    let count = ends.last().copied().unwrap_or(0);
    if count > MAX_POINTS {
        return Err(Rejection::OutlineTooLarge);
    }
    // A glyph without contours may end here.
    if contours == 0 {
        return Ok(Vec::new());
    }
    if record.i16()? != 0 {
        return Err(Rejection::HintingUnsupported);
    }
    let mut flags = Vec::with_capacity(count);
    while flags.len() < count {
        let flag = record.byte()?;
        let repeats = if flag & REPEATS != 0 {
            record.byte()?
        } else {
            0
        };
        flags.resize(flags.len() + 1 + usize::from(repeats), flag);
    }
    if flags.len() > count {
        return Err(malformed);
    }
    let across = record.coordinates(&flags, 0x02, 0x10)?;
    let up = record.coordinates(&flags, 0x04, 0x20)?;
    let mut points = flags
        .iter()
        .zip(across.into_iter().zip(up))
        .map(|(flag, (x, y))| OutlinePoint {
            x,
            y: -y,
            on_curve: flag & ON_CURVE != 0,
        });
    let mut start = 0;
    Ok(ends
        .into_iter()
        .map(|end| {
            let contour = points.by_ref().take(end - start).collect();
            start = end;
            contour
        })
        .collect())
}

/// The path data of TrueType contours, with a point implied between two that are off the curve.
fn outline(contours: &[Vec<OutlinePoint>]) -> String {
    let middle = |from: OutlinePoint, to: OutlinePoint| OutlinePoint {
        x: (from.x + to.x) / 2.0,
        y: (from.y + to.y) / 2.0,
        on_curve: true,
    };
    let mut path = String::new();
    for contour in contours {
        let (Some(&first), Some(&last)) = (contour.first(), contour.last()) else {
            continue;
        };
        let start = match (first.on_curve, last.on_curve) {
            (true, _) => first,
            (false, true) => last,
            (false, false) => middle(last, first),
        };
        path += &format!("M{} {}", start.x, start.y);
        let mut control: Option<OutlinePoint> = None;
        let rest = contour.iter().copied().skip(usize::from(first.on_curve));
        for point in rest.chain([start]) {
            match (control, point.on_curve) {
                (None, true) => path += &format!("L{} {}", point.x, point.y),
                (Some(control), true) => {
                    path += &format!("Q{} {} {} {}", control.x, control.y, point.x, point.y);
                }
                (None, false) => {}
                (Some(control), false) => {
                    let implied = middle(control, point);
                    path += &format!("Q{} {} {} {}", control.x, control.y, implied.x, implied.y);
                }
            }
            control = (!point.on_curve).then_some(point);
        }
        path.push('Z');
    }
    path
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: u32 = 20;
    const HEIGHT: u32 = 40;
    const FOREGROUND: [u8; 3] = [200, 100, 50];

    /// A registration written as on the wire, without its codepoint: keys, then the payload.
    fn parse(request: &str) -> Result<Glyph, Rejection> {
        let (keys, payload) = request.rsplit_once(';').unwrap();
        Glyph::parse(
            &|name| {
                keys.split(';')
                    .filter_map(|field| field.split_once('='))
                    .find_map(|(key, value)| (key == name).then_some(value))
            },
            payload,
        )
    }

    /// The glyph's kind and its pixels, in one cell with the baseline 30 down.
    fn drawn(request: &str) -> (GlyphKind, Vec<[u8; 4]>) {
        let mut out = vec![0; (WIDTH * HEIGHT * 4) as usize];
        let kind = parse(request)
            .unwrap()
            .draw(FOREGROUND, (WIDTH, HEIGHT), 30.0, &mut out)
            .unwrap();
        (kind, out.as_chunks::<4>().0.to_vec())
    }

    /// The left, top, right and bottom of the solid pixels, the last two exclusive.
    fn ink(request: &str) -> [usize; 4] {
        let (_, pixels) = drawn(request);
        let solid: Vec<_> = (0..pixels.len())
            .filter(|&index| pixels[index][3] > 200)
            .map(|index| (index % WIDTH as usize, index / WIDTH as usize))
            .collect();
        let across = || solid.iter().map(|&(x, _)| x);
        let down = || solid.iter().map(|&(_, y)| y);
        [
            across().min().unwrap(),
            down().min().unwrap(),
            across().max().unwrap() + 1,
            down().max().unwrap() + 1,
        ]
    }

    /// A `glyf` record of one contour, with every coordinate in full.
    fn record(points: &[(i16, i16, bool)]) -> Vec<u8> {
        let mut record = vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 0];
        record.extend((points.len() as u16 - 1).to_be_bytes());
        record.extend([0, 0]);
        record.extend(points.iter().map(|&(.., on_curve)| u8::from(on_curve)));
        let across = points.iter().map(|point| point.0);
        let up = points.iter().map(|point| point.1);
        for axis in [across.collect::<Vec<_>>(), up.collect()] {
            let mut previous = 0;
            for value in axis {
                record.extend((value - previous).to_be_bytes());
                previous = value;
            }
        }
        record
    }

    fn square(left: i16, bottom: i16, side: i16) -> String {
        BASE64.encode(record(&[
            (left, bottom, true),
            (left, bottom + side, true),
            (left + side, bottom + side, true),
            (left + side, bottom, true),
        ]))
    }

    #[test]
    fn a_vg_glyph_is_placed_as_an_svg_viewbox() {
        let full = "M0 0H10V10H0z";
        for (keys, expected) in [
            ("vb=0,0,10,10", [0, 10, 20, 30]),
            ("vb=0 0 10 10;align=start,start", [0, 0, 20, 20]),
            ("vb=0,0,10,10;align=center,end", [0, 20, 20, 40]),
            ("vb=0,0,10,10;fit=stretch", [0, 0, 20, 40]),
            ("vb=0,0,10,10;fit=cover", [0, 0, 20, 40]),
            ("vb=-5,0,20,20", [5, 10, 15, 20]),
        ] {
            assert_eq!(
                ink(&format!("fmt=vg;{keys};fill=nonzero,fg:{full}")),
                expected,
                "{keys}"
            );
        }
    }

    #[test]
    fn a_glyf_glyph_is_placed_by_its_declared_extent() {
        let whole = square(0, 0, 1000);
        for (keys, expected) in [
            ("upm=1000;aw=1000;lh=1000", [0, 10, 20, 30]),
            ("aw=1000;size=advance;align=center,start", [0, 20, 20, 40]),
            ("aw=1000;align=center,end", [0, 0, 20, 20]),
            ("aw=1000;align=center,baseline", [0, 10, 20, 30]),
            ("aw=1000;ymin=-1000;align=center,baseline", [0, 10, 20, 30]),
            ("aw=1000;ymin=-1000;align=center,start", [0, 0, 20, 20]),
            ("aw=1000;size=stretch", [0, 0, 20, 40]),
            ("aw=1000;size=height", [0, 0, 20, 40]),
            ("aw=2000;align=start,end", [0, 0, 10, 10]),
            ("aw=1000;pad=0.25,0,0.25,0.5;size=stretch", [10, 10, 20, 30]),
            // Insets that leave nothing are ignored.
            ("aw=1000;pad=0.5,0,0.5,0;size=stretch", [0, 0, 20, 40]),
        ] {
            assert_eq!(ink(&format!("{keys};{whole}")), expected, "{keys}");
        }
    }

    #[test]
    fn an_undeclared_extent_is_the_outlines_own_but_no_larger_than_its_em() {
        assert_eq!(
            ink(&format!("upm=1000;{}", square(300, 300, 1000))),
            [0, 10, 20, 30]
        );
        assert_eq!(
            ink(&format!("upm=1000;{}", square(300, 300, 500))),
            [5, 15, 15, 25]
        );
    }

    #[test]
    fn a_curve_bends_through_an_implied_point() {
        // A circle's four corners, all off the curve.
        let circle = BASE64.encode(record(&[
            (0, 0, false),
            (0, 1000, false),
            (1000, 1000, false),
            (1000, 0, false),
        ]));
        let (_, pixels) = drawn(&format!("aw=1000;{circle}"));
        let alpha = |x: usize, y: usize| pixels[y * WIDTH as usize + x][3];
        assert_eq!(alpha(10, 20), 255);
        assert_eq!(alpha(0, 10), 0);
        assert_ne!(alpha(10, 10), 0);
    }

    #[test]
    fn foreground_glyphs_are_coverage_and_others_have_their_colours() {
        let layer = |colour: &str| format!("fill=nonzero,{colour}:M0 0H10V10H0z");
        let (kind, pixels) = drawn(&format!("fmt=vg;vb=0,0,10,10;{}", layer("fg")));
        assert_eq!((kind, pixels[410]), (GlyphKind::Coverage, [255; 4]));
        let (kind, pixels) = drawn(&format!("fmt=vg;vb=0,0,10,10;{}", layer("#112233")));
        assert_eq!((kind, pixels[410]), (GlyphKind::Color, [17, 34, 51, 255]));

        let mixed = format!(
            "fmt=vg;vb=0,0,10,10;{}|fill=nonzero,fg:M5 0H10V10H5z",
            layer("#112233")
        );
        assert!(parse(&mixed).unwrap().mixes_foreground());
        let (_, pixels) = drawn(&mixed);
        assert_eq!(
            (pixels[402], pixels[418]),
            ([17, 34, 51, 255], [200, 100, 50, 255])
        );
    }

    #[test]
    fn a_clip_hides_only_the_layers_it_covers() {
        let fill = "fill=nonzero,fg:M0 0H10V5H0z";
        let below = "fill=nonzero,fg:M0 5H10V10H0z";
        let request = format!("fmt=vg;vb=0,0,10,10;clip=1,nonzero:M0 0H5V10H0z|{fill}|{below}");
        let (_, pixels) = drawn(&request);
        let alpha = |x: usize, y: usize| pixels[y * WIDTH as usize + x][3];
        assert_eq!([alpha(4, 12), alpha(15, 12)], [255, 0]);
        assert_eq!([alpha(4, 28), alpha(15, 28)], [255, 255]);
        let empty = format!("fmt=vg;vb=0,0,10,10;clip=1,nonzero:M0 0|{fill}");
        assert!(drawn(&empty).1.iter().all(|pixel| pixel[3] == 0));
    }

    #[test]
    fn gradients_run_between_their_stops() {
        let (_, pixels) = drawn(
            "fmt=vg;vb=0,0,10,10;fill=nonzero,lin(0 0 10 0 / 0 #000000 / 1 #ffffff):M0 0H10V10H0z",
        );
        let row = |x: usize| pixels[20 * WIDTH as usize + x][0];
        assert!(row(0) < 20 && (110..150).contains(&row(10)) && row(19) > 235);
        // One with no extent is its last stop.
        let (_, pixels) = drawn(
            "fmt=vg;vb=0,0,10,10;fill=nonzero,rad(5 5 2 5 5 2 / 0 #000000 / 1 #ff0000):M0 0H10V10H0z",
        );
        assert_eq!(pixels[410], [255, 0, 0, 255]);
    }

    #[test]
    fn a_radial_gradient_paints_only_the_cone_between_its_circles() {
        for circles in ["0 5 0 6 5 2", "6 5 2 0 5 0"] {
            let (_, pixels) = drawn(&format!(
                "fmt=vg;vb=0,0,10,10;fill=nonzero,rad({circles} / 0 #000000 / 1 #ff0000):M0 0H10V10H0z"
            ));
            let alpha = |x: usize, y: usize| pixels[y * WIDTH as usize + x][3];
            assert_eq!([alpha(12, 20), alpha(2, 11)], [255, 0], "{circles}");
        }
    }

    #[test]
    fn a_registration_is_refused_for_its_first_problem() {
        let composite = BASE64.encode([0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0]);
        let mut hinted = record(&[(0, 0, true), (9, 9, true)]);
        hinted[13] = 1;
        let mut huge = record(&[(0, 0, true)]);
        huge[10..12].copy_from_slice(&5461_u16.to_be_bytes());
        let mut cut = record(&[(0, 0, true), (9, 9, true)]);
        cut.pop();
        let long = "A".repeat(43_696);
        for (request, expected) in [
            ("fmt=colrv1;AAAA".to_owned(), Rejection::UnsupportedFormat),
            ("fmt=vg;width=3;".to_owned(), Rejection::MalformedPayload),
            (
                "fmt=vg;fill=nonzero,fg:M1 1".to_owned(),
                Rejection::MalformedPayload,
            ),
            (
                "fmt=vg;vb=0,0,0,1;fill=nonzero,fg:M0 0".to_owned(),
                Rejection::MalformedPayload,
            ),
            (
                "fmt=vg;vb=0,0,1,1;align=center,baseline;fill=nonzero,fg:M0 0".to_owned(),
                Rejection::MalformedPayload,
            ),
            (
                format!("fmt=vg;vb=0,0,1,1;{}", "?".repeat(32 * 1024 + 1)),
                Rejection::PayloadTooLarge,
            ),
            (format!("upm=0;{long}"), Rejection::MalformedPayload),
            (format!("pad=0,0,0;{long}"), Rejection::MalformedPayload),
            (format!("upm=1000;{long}"), Rejection::PayloadTooLarge),
            // Too long comes before not being base64 at all.
            (
                format!("upm=1000;{}", "?".repeat(43_696)),
                Rejection::PayloadTooLarge,
            ),
            ("upm=1000;?".to_owned(), Rejection::MalformedPayload),
            (
                format!("upm=1000;{composite}"),
                Rejection::CompositeUnsupported,
            ),
            (
                format!("upm=1000;{}", BASE64.encode(hinted)),
                Rejection::HintingUnsupported,
            ),
            (
                format!("upm=1000;{}", BASE64.encode(huge)),
                Rejection::OutlineTooLarge,
            ),
            (
                format!("upm=1000;{}", BASE64.encode(cut)),
                Rejection::MalformedPayload,
            ),
        ] {
            let shown = request.get(..60).unwrap_or(&request);
            assert_eq!(parse(&request).err(), Some(expected), "{shown}");
        }
    }

    #[test]
    fn an_empty_or_flat_outline_draws_nothing() {
        let flat = BASE64.encode(record(&[(0, 0, true), (0, 900, true)]));
        for request in [
            format!("upm=1000;{}", BASE64.encode([0; 10])),
            format!("size=cover;{flat}"),
        ] {
            assert!(
                drawn(&request).1.iter().all(|pixel| pixel[3] == 0),
                "{request}"
            );
        }
    }

    /// Whatever a program sends is drawn on a thread that must not die.
    #[test]
    fn garbled_registrations_never_panic() {
        let seeds = [
            format!("aw=1;lh=1;size=cover;{}", square(-32_000, 32_000, 500)),
            format!("upm=1;{}", square(0, 0, 32_767)),
            "fmt=vg;vb=0,0,24,24;stroke=2/miter9,fg@.5:M4 4a8 8 30 1 1 9 2zQ1 2 3 4T9 9".to_owned(),
            "fmt=vg;vb=0,0,4,16000;fit=cover;clip=1,evenodd,m 9 1 2 9 0 0:M0 0H4V4z|fill=nonzero,rad(1 1 9 3 3 0 repeat / 0 #ff000080 / .1 fg / 1 #00ff00):M0 0H4V4H0z".to_owned(),
        ];
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        let mut random = |below: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % below as u64) as usize
        };
        let bytes = b"0123456789.-+eE,;/|:= MmLlHhVvCcSsQqTtAaZz#fg@AB";
        let mut accepted = 0;
        for round in 0..20_000 {
            let mut request = seeds[round % seeds.len()].clone().into_bytes();
            for _ in 0..random(4) {
                let at = random(request.len());
                request[at] = bytes[random(bytes.len())];
            }
            let request = String::from_utf8(request).unwrap();
            if request.contains(';')
                && let Ok(glyph) = parse(&request)
            {
                accepted += 1;
                let mut out = vec![0; (WIDTH * HEIGHT * 4) as usize];
                glyph.draw(FOREGROUND, (WIDTH, HEIGHT), 30.0, &mut out);
            }
        }
        assert!(accepted > 5_000, "only {accepted} were drawn");
    }
}
