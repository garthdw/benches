//! The `vg` payload of the Glyph Protocol: SVG path data in layers of fills, strokes and clips.
//! Section numbers are those of <https://github.com/raphamorim/rio/blob/main/specs/glyph-protocol.md>.

use rune_svg::{Point, Transform};

use crate::glyph::Rejection;

type Result<T> = std::result::Result<T, Rejection>;

const MAX_LAYERS: usize = 128;
const MAX_STOPS: usize = 16;
const MAX_SEGMENTS: u32 = 2048;
/// Of path in total, in viewBox sizes.
const MAX_LENGTH: f64 = 64.0;
/// The most a matrix may stretch or shrink a length by.
const MAX_STRETCH: f64 = 4096.0;

/// The viewBox, and the side of it that the limits are measured in (§8.9.5).
#[derive(Clone, Copy)]
pub(crate) struct ViewBox {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub size: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Colour {
    /// The cell's foreground, with an alpha.
    Foreground(f32),
    Fixed([u8; 4]),
}

impl Colour {
    /// Attributes that paint with it, named from `property`, such as `fill` or `stop`.
    fn attributes(self, property: &str) -> String {
        let (colour, alpha) = match self {
            Self::Foreground(alpha) => ("currentColor".to_owned(), alpha),
            Self::Fixed([red, green, blue, alpha]) => (
                format!("#{red:02x}{green:02x}{blue:02x}"),
                f32::from(alpha) / 255.0,
            ),
        };
        let name = if property == "stop" {
            "stop-color"
        } else {
            property
        };
        format!(r#"{name}="{colour}" {property}-opacity="{alpha}""#)
    }
}

#[derive(Debug, PartialEq)]
pub(crate) enum Axis {
    Linear([f32; 4]),
    /// The focal circle, then the outer one, each as centre and radius.
    Radial([f32; 6]),
}

#[derive(Debug, PartialEq)]
pub(crate) enum Paint {
    Solid(Colour),
    Gradient {
        axis: Axis,
        /// As SVG's `spreadMethod`.
        spread: &'static str,
        matrix: Transform,
        stops: Vec<(f32, Colour)>,
    },
}

impl Paint {
    pub fn colours(&self) -> impl Iterator<Item = Colour> {
        let (solid, stops) = match self {
            Self::Solid(colour) => (Some(*colour), [].as_slice()),
            Self::Gradient { stops, .. } => (None, stops.as_slice()),
        };
        solid
            .into_iter()
            .chain(stops.iter().map(|&(_, colour)| colour))
    }

    /// The gradient's element, if it is one, and the attributes that paint `property` with it.
    fn svg(&self, property: &str, id: &str) -> (String, String) {
        let (axis, spread, matrix, stops) = match self {
            Self::Solid(colour) => return (String::new(), colour.attributes(property)),
            Self::Gradient {
                axis,
                spread,
                matrix,
                stops,
            } => (axis, spread, matrix, stops),
        };
        let (element, geometry) = match axis {
            Axis::Linear([x1, y1, x2, y2]) => (
                "linearGradient",
                format!(r#"x1="{x1}" y1="{y1}" x2="{x2}" y2="{y2}""#),
            ),
            Axis::Radial([fx, fy, focal_radius, cx, cy, radius]) => {
                // SVG moves a focal point into the circle and paints a circle with no radius
                // flat. The protocol does neither, and any radius above zero avoids both.
                let [focal_radius, radius] =
                    [focal_radius, radius].map(|radius| radius.max(f32::MIN_POSITIVE));
                (
                    "radialGradient",
                    format!(
                        r#"fx="{fx}" fy="{fy}" fr="{focal_radius}" cx="{cx}" cy="{cy}" r="{radius}""#
                    ),
                )
            }
        };
        let stops: String = stops
            .iter()
            .map(|(offset, colour)| {
                format!(r#"<stop offset="{offset}" {}/>"#, colour.attributes("stop"))
            })
            .collect();
        let matrix = svg_matrix(*matrix);
        let gradient = format!(
            r#"<{element} id="{id}" gradientUnits="userSpaceOnUse" {geometry} spreadMethod="{spread}" gradientTransform="{matrix}">{stops}</{element}>"#
        );
        (gradient, format!(r#"{property}="url(#{id})""#))
    }
}

/// A stroke's style, in the words that SVG shares with the payload.
#[derive(Debug, PartialEq)]
pub(crate) struct Stroke {
    width: f32,
    cap: &'static str,
    join: &'static str,
    miter_limit: f32,
}

#[derive(Debug, PartialEq)]
pub(crate) enum Kind {
    /// With SVG's `fill-rule`.
    Fill(&'static str, Paint),
    Stroke(Stroke, Paint),
    /// Hides the next layers, this many, outside the path.
    Clip(usize, &'static str),
}

#[derive(Debug, PartialEq)]
pub(crate) struct Layer {
    pub kind: Kind,
    /// From the path's coordinates to the viewBox's.
    pub matrix: Transform,
    /// SVG path data, empty when it draws nothing.
    pub path: String,
}

impl Layer {
    pub fn paint(&self) -> Option<&Paint> {
        match &self.kind {
            Kind::Fill(_, paint) | Kind::Stroke(_, paint) => Some(paint),
            Kind::Clip(..) => None,
        }
    }
}

fn svg_matrix(matrix: Transform) -> String {
    let Transform {
        xx,
        xy,
        yx,
        yy,
        x,
        y,
    } = matrix;
    format!("matrix({xx} {xy} {yx} {yy} {x} {y})")
}

/// The layers as SVG elements, in the coordinates of the viewBox.
pub(crate) fn svg(layers: &[Layer]) -> String {
    let mut svg = String::new();
    let mut clip: Option<(usize, String)> = None;
    for (index, layer) in layers.iter().enumerate() {
        let id = format!("l{index}");
        let path = format!(
            r#"d="{}" transform="{}""#,
            layer.path,
            svg_matrix(layer.matrix)
        );
        let (paint, attributes) = match &layer.kind {
            Kind::Clip(count, rule) => {
                svg +=
                    &format!(r#"<clipPath id="{id}"><path clip-rule="{rule}" {path}/></clipPath>"#);
                clip = Some((index + count, id));
                continue;
            }
            Kind::Fill(rule, paint) => {
                let (paint, fill) = paint.svg("fill", &id);
                (paint, format!(r#"fill-rule="{rule}" {fill}"#))
            }
            Kind::Stroke(stroke, paint) => {
                let (paint, colour) = paint.svg("stroke", &id);
                let Stroke {
                    width,
                    cap,
                    join,
                    miter_limit,
                } = stroke;
                (
                    paint,
                    format!(
                        r#"fill="none" {colour} stroke-width="{width}" stroke-linecap="{cap}" stroke-linejoin="{join}" stroke-miterlimit="{miter_limit}""#
                    ),
                )
            }
        };
        svg += &paint;
        let element = format!("<path {attributes} {path}/>");
        // On a group, as a path's own clip would go through its matrix too.
        svg += &match &clip {
            Some((last, clip)) if index <= *last => {
                format!(r#"<g clip-path="url(#{clip})">{element}</g>"#)
            }
            _ => element,
        };
    }
    svg
}

pub(crate) fn parse(payload: &str, view: ViewBox) -> Result<Vec<Layer>> {
    if !payload.bytes().all(|byte| (0x20..=0x7E).contains(&byte)) {
        return Err(Rejection::MalformedPayload);
    }
    if payload.split('|').count() > MAX_LAYERS {
        return Err(Rejection::OutlineTooLarge);
    }
    let mut budget = Budget {
        view,
        segments: 0,
        length: 0.0,
    };
    let layers = payload
        .split('|')
        .map(|layer| parse_layer(layer, &mut budget))
        .collect::<Result<Vec<_>>>()?;
    for (index, layer) in layers.iter().enumerate() {
        if let Kind::Clip(count, _) = layer.kind {
            let clipped = layers.get(index + 1..index + 1 + count);
            if clipped.is_none_or(|clipped| clipped.iter().any(|layer| layer.paint().is_none())) {
                return Err(Rejection::MalformedPayload);
            }
        }
    }
    Ok(layers)
}

fn parse_layer(layer: &str, budget: &mut Budget) -> Result<Layer> {
    let (header, data) = layer.split_once(':').ok_or(Rejection::MalformedPayload)?;
    let (name, header) = header.split_once('=').ok_or(Rejection::MalformedPayload)?;
    let mut header = Scanner::new(header);
    let kind = match name {
        "fill" => {
            let rule = header.fill_rule()?;
            header.expect(b',')?;
            Kind::Fill(rule, header.paint()?)
        }
        "stroke" => {
            let stroke = header.stroke()?;
            header.expect(b',')?;
            Kind::Stroke(stroke, header.paint()?)
        }
        "clip" => {
            let count = (header.word().parse().ok())
                .filter(|count| (1..MAX_LAYERS).contains(count))
                .ok_or(Rejection::MalformedPayload)?;
            header.expect(b',')?;
            Kind::Clip(count, header.fill_rule()?)
        }
        _ => return Err(Rejection::MalformedPayload),
    };
    let matrix = if header.take(b',') {
        header.expect(b'm')?;
        header.matrix()?
    } else {
        Transform::IDENTITY
    };
    header.end()?;
    let stroke_width = match &kind {
        Kind::Stroke(stroke, _) => f64::from(stroke.width) * stretch(matrix).1,
        _ => 0.0,
    };
    if stroke_width > f64::from(budget.view.size) {
        return Err(Rejection::MalformedPayload);
    }
    let path = Outline::new(budget, matrix, stroke_width).parse(data)?;
    Ok(Layer { kind, matrix, path })
}

/// The least and most that `matrix` stretches a length by: its singular values.
fn stretch(matrix: Transform) -> (f64, f64) {
    let [a, b, c, d] = [matrix.xx, matrix.xy, matrix.yx, matrix.yy].map(f64::from);
    let most = ((a + d).hypot(b - c) + (a - d).hypot(b + c)) / 2.0;
    ((a * d - b * c).abs() / most, most)
}

/// Reads the text of a payload, a key's list of numbers or a layer's header.
pub(crate) struct Scanner<'a> {
    text: &'a str,
    at: usize,
}

impl<'a> Scanner<'a> {
    pub fn new(text: &'a str) -> Self {
        Self { text, at: 0 }
    }

    fn peek(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }

    fn take(&mut self, byte: u8) -> bool {
        let found = self.peek() == Some(byte);
        self.at += usize::from(found);
        found
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.take(byte) {
            Ok(())
        } else {
            Err(Rejection::MalformedPayload)
        }
    }

    pub fn end(&self) -> Result<()> {
        if self.at == self.text.len() {
            Ok(())
        } else {
            Err(Rejection::MalformedPayload)
        }
    }

    fn take_while(&mut self, matches: impl Fn(u8) -> bool) -> &'a str {
        let start = self.at;
        while self.peek().is_some_and(&matches) {
            self.at += 1;
        }
        self.text.get(start..self.at).unwrap_or_default()
    }

    fn word(&mut self) -> &'a str {
        self.take_while(|byte| byte.is_ascii_alphanumeric())
    }

    fn spaces(&mut self) {
        self.take_while(|byte| byte == b' ');
    }

    /// Skips what may stand between two numbers, and says whether it held a comma.
    fn separator(&mut self) -> bool {
        self.spaces();
        let comma = self.take(b',');
        self.spaces();
        comma
    }

    /// A number as path data writes it (§8.9.2): `1.` is not one.
    pub fn number(&mut self) -> Result<f32> {
        let digits =
            |scanner: &mut Self| !scanner.take_while(|byte| byte.is_ascii_digit()).is_empty();
        let start = self.at;
        if !self.take(b'-') {
            self.take(b'+');
        }
        let whole = digits(self);
        let point = self.take(b'.');
        if (point || !whole) && !(point && digits(self)) {
            return Err(Rejection::MalformedPayload);
        }
        let mantissa = self.at;
        if self.take(b'e') || self.take(b'E') {
            if !self.take(b'-') {
                self.take(b'+');
            }
            if !digits(self) {
                self.at = mantissa;
            }
        }
        let number: f32 = (self.text.get(start..self.at))
            .and_then(|number| number.parse().ok())
            .ok_or(Rejection::MalformedPayload)?;
        if number.is_finite() {
            Ok(number)
        } else {
            Err(Rejection::OutlineTooLarge)
        }
    }

    pub fn numbers<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut numbers = [0.0; N];
        for (index, number) in numbers.iter_mut().enumerate() {
            if index > 0 {
                self.separator();
            }
            *number = self.number()?;
        }
        Ok(numbers)
    }

    /// The numbers of a matrix, after its `m`.
    fn matrix(&mut self) -> Result<Transform> {
        self.spaces();
        let [a, b, c, d, e, f] = self.numbers()?;
        let matrix = Transform::new(a, b, c, d, e, f);
        let (least, most) = stretch(matrix);
        // A zero matrix has no singular values to compare, and is NaN here.
        if least >= 1.0 / MAX_STRETCH && most <= MAX_STRETCH {
            Ok(matrix)
        } else {
            Err(Rejection::MalformedPayload)
        }
    }

    fn fill_rule(&mut self) -> Result<&'static str> {
        match self.word() {
            "nonzero" => Ok("nonzero"),
            "evenodd" => Ok("evenodd"),
            _ => Err(Rejection::MalformedPayload),
        }
    }

    /// `<width>[/<style>[/<style>]]`.
    fn stroke(&mut self) -> Result<Stroke> {
        let width = self.number()?;
        if width <= 0.0 {
            return Err(Rejection::MalformedPayload);
        }
        let (mut cap, mut join, mut rounds) = (None, None, 0);
        while self.take(b'/') {
            let style = self.take_while(|byte| byte.is_ascii_alphabetic());
            let repeated = match style {
                "round" => {
                    rounds += 1;
                    false
                }
                "butt" => cap.replace("butt").is_some(),
                "square" => cap.replace("square").is_some(),
                "bevel" => join.replace(("bevel", 4.0)).is_some(),
                "miter" => {
                    let limit = if self.peek().is_some_and(|byte| byte.is_ascii_digit()) {
                        self.number()?
                    } else {
                        4.0
                    };
                    !(1.0..=1000.0).contains(&limit) || join.replace(("miter", limit)).is_some()
                }
                _ => true,
            };
            let styles = usize::from(cap.is_some()) + usize::from(join.is_some()) + rounds;
            if repeated || styles > 2 {
                return Err(Rejection::MalformedPayload);
            }
        }
        let (join, miter_limit) = join.unwrap_or(("round", 4.0));
        Ok(Stroke {
            width,
            cap: cap.unwrap_or("round"),
            join,
            miter_limit,
        })
    }

    fn colour(&mut self) -> Result<Colour> {
        if self.take(b'#') {
            let digits = self.word();
            let value = u32::from_str_radix(digits, 16).map_err(|_| Rejection::MalformedPayload)?;
            return match digits.len() {
                6 => Ok(Colour::Fixed((value << 8 | 0xFF).to_be_bytes())),
                8 => Ok(Colour::Fixed(value.to_be_bytes())),
                _ => Err(Rejection::MalformedPayload),
            };
        }
        self.expect(b'f')?;
        self.expect(b'g')?;
        let alpha = if self.take(b'@') { self.number()? } else { 1.0 };
        if (0.0..=1.0).contains(&alpha) {
            Ok(Colour::Foreground(alpha))
        } else {
            Err(Rejection::MalformedPayload)
        }
    }

    fn paint(&mut self) -> Result<Paint> {
        let rest = self.text.get(self.at..).unwrap_or_default();
        let linear = rest.starts_with("lin(");
        if !linear && !rest.starts_with("rad(") {
            return self.colour().map(Paint::Solid);
        }
        self.at += "lin(".len();
        self.spaces();
        let axis = if linear {
            Axis::Linear(self.numbers()?)
        } else {
            Axis::Radial(self.numbers()?)
        };
        if let Axis::Radial([_, _, focal_radius, _, _, radius]) = axis
            && (focal_radius < 0.0 || radius < 0.0)
        {
            return Err(Rejection::MalformedPayload);
        }
        self.spaces();
        let mut word = self.take_while(|byte| byte.is_ascii_alphabetic());
        let spread = match word {
            "pad" => Some("pad"),
            "reflect" => Some("reflect"),
            "repeat" => Some("repeat"),
            _ => None,
        };
        if spread.is_some() {
            self.spaces();
            word = self.take_while(|byte| byte.is_ascii_alphabetic());
        }
        let matrix = match word {
            "" => Transform::IDENTITY,
            "m" => self.matrix()?,
            _ => return Err(Rejection::MalformedPayload),
        };
        self.spaces();
        let mut stops: Vec<(f32, Colour)> = Vec::new();
        while self.take(b'/') {
            self.spaces();
            let offset = self.number()?;
            self.expect(b' ')?;
            self.spaces();
            let least = stops.last().map_or(0.0, |&(offset, _)| offset);
            if !(least..=1.0).contains(&offset) {
                return Err(Rejection::MalformedPayload);
            }
            if stops.len() == MAX_STOPS {
                return Err(Rejection::OutlineTooLarge);
            }
            stops.push((offset, self.colour()?));
            self.spaces();
        }
        self.expect(b')')?;
        if stops.len() < 2 {
            return Err(Rejection::MalformedPayload);
        }
        Ok(Paint::Gradient {
            axis,
            spread: spread.unwrap_or("pad"),
            matrix,
            stops,
        })
    }
}

/// What the payload's paths have used of its limits (§8.9.5).
struct Budget {
    view: ViewBox,
    segments: u32,
    length: f64,
}

/// Rewrites a layer's path data with absolute commands, and arcs as cubics.
struct Outline<'a> {
    budget: &'a mut Budget,
    matrix: Transform,
    /// In viewBox units, counted once for each segment.
    stroke_width: f64,
    path: String,
    start: Point,
    current: Point,
    /// The last control point of the previous curve, and whether it was a cubic.
    control: Option<(Point, bool)>,
    /// Whether a subpath is open for the next segment to join.
    open: bool,
    draws: bool,
}

impl<'a> Outline<'a> {
    fn new(budget: &'a mut Budget, matrix: Transform, stroke_width: f64) -> Self {
        Self {
            budget,
            matrix,
            stroke_width,
            path: String::new(),
            start: Point::ZERO,
            current: Point::ZERO,
            control: None,
            open: false,
            draws: false,
        }
    }

    /// Counts a segment through `points`, each of which must lie near the viewBox.
    fn count(&mut self, points: &[Point]) -> Result<()> {
        let view = self.budget.view;
        let mut length = self.stroke_width;
        let mut previous: Option<Point> = None;
        for &point in points {
            let point = self.matrix.transform_point(point);
            let near = |value: f32, start: f32, extent: f32| {
                (start - view.size..=start + extent + view.size).contains(&value)
            };
            if !near(point.x, view.x, view.width) || !near(point.y, view.y, view.height) {
                return Err(Rejection::OutlineTooLarge);
            }
            if let Some(previous) = previous {
                length += f64::from(point.x - previous.x).hypot(f64::from(point.y - previous.y));
            }
            previous = Some(point);
        }
        self.budget.segments += 1;
        self.budget.length += length;
        if self.budget.segments > MAX_SEGMENTS
            || self.budget.length > MAX_LENGTH * f64::from(view.size)
        {
            return Err(Rejection::OutlineTooLarge);
        }
        Ok(())
    }

    fn move_to(&mut self, to: Point) -> Result<()> {
        self.count(&[to])?;
        self.path += &format!("M{} {}", to.x, to.y);
        (self.start, self.current, self.open) = (to, to, true);
        Ok(())
    }

    /// Drawing after a close starts at the closed subpath's start.
    fn draw(&mut self) -> Result<()> {
        self.draws = true;
        if self.open {
            Ok(())
        } else {
            self.move_to(self.start)
        }
    }

    fn line_to(&mut self, to: Point) -> Result<()> {
        self.draw()?;
        self.count(&[self.current, to])?;
        self.path += &format!("L{} {}", to.x, to.y);
        self.current = to;
        Ok(())
    }

    fn quad_to(&mut self, control: Point, to: Point) -> Result<()> {
        self.draw()?;
        self.count(&[self.current, control, to])?;
        self.path += &format!("Q{} {} {} {}", control.x, control.y, to.x, to.y);
        (self.current, self.control) = (to, Some((control, false)));
        Ok(())
    }

    fn cubic_to(&mut self, first: Point, second: Point, to: Point) -> Result<()> {
        self.draw()?;
        self.count(&[self.current, first, second, to])?;
        self.path += &format!(
            "C{} {} {} {} {} {}",
            first.x, first.y, second.x, second.y, to.x, to.y
        );
        (self.current, self.control) = (to, Some((second, true)));
        Ok(())
    }

    fn close(&mut self) -> Result<()> {
        if self.open {
            self.count(&[self.current, self.start])?;
            self.path.push('Z');
            (self.current, self.open) = (self.start, false);
        }
        Ok(())
    }

    /// The previous curve's control point mirrored in the current point, if it was the same kind.
    fn reflected(&self, control: Option<(Point, bool)>, cubic: bool) -> Point {
        match control {
            Some((control, was_cubic)) if was_cubic == cubic => {
                self.current + (self.current - control)
            }
            _ => self.current,
        }
    }

    /// An arc as a cubic for each quarter turn, from SVG 2's implementation notes (B.2.4, B.2.5).
    fn arc_to(
        &mut self,
        [rx, ry, rotation]: [f32; 3],
        large: bool,
        sweep: bool,
        to: Point,
    ) -> Result<()> {
        if self.current == to {
            return Ok(());
        }
        if rx == 0.0 || ry == 0.0 {
            return self.line_to(to);
        }
        let (mut rx, mut ry) = (f64::from(rx).abs(), f64::from(ry).abs());
        let (sin, cos) = f64::from(rotation).to_radians().sin_cos();
        let from = self.current;
        let half_x = f64::from(from.x - to.x) / 2.0;
        let half_y = f64::from(from.y - to.y) / 2.0;
        let x = cos * half_x + sin * half_y;
        let y = cos * half_y - sin * half_x;
        let oversize = (x / rx).powi(2) + (y / ry).powi(2);
        if oversize > 1.0 {
            rx *= oversize.sqrt();
            ry *= oversize.sqrt();
        }
        let distance = (x / rx).powi(2) + (y / ry).powi(2);
        let offset =
            (1.0 / distance - 1.0).max(0.0).sqrt() * if large == sweep { -1.0 } else { 1.0 };
        let (centre_x, centre_y) = (offset * rx * y / ry, -offset * ry * x / rx);
        let start = ((y - centre_y) / ry).atan2((x - centre_x) / rx);
        let end = ((-y - centre_y) / ry).atan2((-x - centre_x) / rx);
        let turn = std::f64::consts::TAU;
        let swept = if sweep {
            (end - start).rem_euclid(turn)
        } else {
            -(start - end).rem_euclid(turn)
        };
        // Rounding must not give an exact half turn a third quarter.
        let quarters = (swept.abs() / std::f64::consts::FRAC_PI_2 - 1e-6)
            .ceil()
            .max(1.0);
        let step = swept / quarters;
        let reach = 4.0 / 3.0 * (step / 4.0).tan();
        let middle_x = f64::from(from.x + to.x) / 2.0;
        let middle_y = f64::from(from.y + to.y) / 2.0;
        let on_page = |x: f64, y: f64| {
            let (x, y) = (centre_x + rx * x, centre_y + ry * y);
            Point::new(
                (cos * x - sin * y + middle_x) as f32,
                (sin * x + cos * y + middle_y) as f32,
            )
        };
        for quarter in 0..quarters as u32 {
            let (sin1, cos1) = (start + step * f64::from(quarter)).sin_cos();
            let (sin2, cos2) = (start + step * f64::from(quarter + 1)).sin_cos();
            let last = f64::from(quarter + 1) == quarters;
            self.cubic_to(
                on_page(cos1 - reach * sin1, sin1 + reach * cos1),
                on_page(cos2 + reach * sin2, sin2 - reach * cos2),
                if last { to } else { on_page(cos2, sin2) },
            )?;
        }
        Ok(())
    }

    fn parse(mut self, data: &str) -> Result<String> {
        let mut data = Scanner::new(data);
        data.spaces();
        if !matches!(data.peek(), Some(b'M' | b'm')) {
            return Err(Rejection::MalformedPayload);
        }
        let mut command = b' ';
        while let Some(next) = data.peek() {
            if next.is_ascii_alphabetic() {
                data.at += 1;
                command = next;
                data.spaces();
            } else {
                command = match command {
                    b'M' => b'L',
                    b'm' => b'l',
                    b'Z' | b'z' => return Err(Rejection::MalformedPayload),
                    other => other,
                };
            }
            self.command(command, &mut data)?;
            if data.separator() && data.peek().is_none_or(|next| next.is_ascii_alphabetic()) {
                return Err(Rejection::MalformedPayload);
            }
        }
        Ok(if self.draws { self.path } else { String::new() })
    }

    fn command(&mut self, command: u8, data: &mut Scanner<'_>) -> Result<()> {
        let from = if command.is_ascii_lowercase() {
            self.current
        } else {
            Point::ZERO
        };
        let point = |x: f32, y: f32| from + Point::new(x, y);
        let control = self.control.take();
        match command.to_ascii_uppercase() {
            b'M' => {
                let [x, y] = data.numbers()?;
                self.move_to(point(x, y))
            }
            b'L' => {
                let [x, y] = data.numbers()?;
                self.line_to(point(x, y))
            }
            b'H' => self.line_to(Point::new(from.x + data.number()?, self.current.y)),
            b'V' => self.line_to(Point::new(self.current.x, from.y + data.number()?)),
            b'C' => {
                let [x1, y1, x2, y2, x, y] = data.numbers()?;
                self.cubic_to(point(x1, y1), point(x2, y2), point(x, y))
            }
            b'S' => {
                let [x2, y2, x, y] = data.numbers()?;
                self.cubic_to(self.reflected(control, true), point(x2, y2), point(x, y))
            }
            b'Q' => {
                let [x1, y1, x, y] = data.numbers()?;
                self.quad_to(point(x1, y1), point(x, y))
            }
            b'T' => {
                let [x, y] = data.numbers()?;
                self.quad_to(self.reflected(control, false), point(x, y))
            }
            b'A' => {
                let radii = data.numbers()?;
                let mut flag = || {
                    data.separator();
                    if data.take(b'1') {
                        Ok(true)
                    } else {
                        data.expect(b'0').map(|()| false)
                    }
                };
                let (large, sweep) = (flag()?, flag()?);
                data.separator();
                let [x, y] = data.numbers()?;
                self.arc_to(radii, large, sweep, point(x, y))?;
                // A curve that follows doesn't reflect an arc.
                self.control = None;
                Ok(())
            }
            b'Z' => self.close(),
            _ => Err(Rejection::MalformedPayload),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEW: ViewBox = ViewBox {
        x: 0.0,
        y: 0.0,
        width: 24.0,
        height: 24.0,
        size: 24.0,
    };

    fn rejected(payload: &str) -> Option<Rejection> {
        parse(payload, VIEW).err()
    }

    fn path(data: &str) -> String {
        let mut layers = parse(&format!("fill=nonzero,fg:{data}"), VIEW).unwrap();
        layers.remove(0).path
    }

    #[test]
    fn path_data_reads_as_svg_does() {
        for (written, same) in [
            ("m1 2l3 4", "M1 2L4 6"),
            ("M1 2 3 4 5 6", "M1 2L3 4L5 6"),
            ("M.5.5L-1-2", "M0.5 0.5 L-1,-2"),
            ("M1 1H5V6h-2v-1", "M1 1L5 1L5 6L3 6L3 5"),
            ("M0 0C1 1 2 1 3 0S5 1 6 0", "M0 0C1 1 2 1 3 0C4 -1 5 1 6 0"),
            ("M0 0Q1 1 2 0T4 0", "M0 0Q1 1 2 0Q3 -1 4 0"),
            ("M0 0L1 0S2 1 3 0", "M0 0L1 0C1 0 2 1 3 0"),
            ("M1 1L2 2ZL3 3", "M1 1L2 2ZM1 1L3 3"),
            ("M1e1 1E0L2 2", "M10 1L2 2"),
            ("M0 0A2 2 0 014 0", "M0 0A2 2 0 0 1 4 0"),
            ("M0 0A0 2 0 0 1 4 0", "M0 0L4 0"),
            // Radii too small for the endpoints grow to reach them.
            ("M0 0A1 1 0 0 1 4 0", "M0 0A2 2 0 0 1 4 0"),
        ] {
            assert_eq!(path(written), path(same), "{written}");
        }
    }

    #[test]
    fn an_arc_stays_on_its_circle() {
        // Each quarter's control points lie within the circle's bounds.
        let path = path("M4 12A8 8 0 1 1 12 20").replace(['M', 'C'], " ");
        let numbers: Vec<f32> = (path.split_whitespace())
            .map(|number| number.parse().unwrap())
            .collect();
        let axis = |offset| numbers.iter().copied().skip(offset).step_by(2);
        let edges = [
            axis(0).fold(f32::INFINITY, f32::min),
            axis(1).fold(f32::INFINITY, f32::min),
            axis(0).fold(f32::NEG_INFINITY, f32::max),
            axis(1).fold(f32::NEG_INFINITY, f32::max),
        ];
        for (edge, expected) in edges.into_iter().zip([4.0, 4.0, 20.0, 20.0]) {
            assert!((edge - expected).abs() < 0.01, "{edges:?}");
        }
    }

    #[test]
    fn a_path_that_only_moves_draws_nothing() {
        assert_eq!(path("M1 1zM2 2"), "");
    }

    #[test]
    fn every_kind_of_layer_and_colour_parses() {
        for payload in [
            "fill=evenodd,#ff8800:M0 0H9V9z",
            "fill=nonzero,#FF880080,m 1 0 0 1 2 2:M0 0H9V9z",
            "fill=nonzero,fg@0.5:M0 0H9V9z",
            "stroke=1.5,fg:M0 0H9",
            "stroke=1/miter,fg:M0 0H9",
            "stroke=1/round/butt,fg:M0 0H9",
            "stroke=1/miter10.5/square,fg:M0 0H9",
            "stroke=1/round/round,fg:M0 0H9",
            "clip=1,nonzero:M0 0H9V9z|fill=nonzero,fg:M0 0H9V9z",
            "fill=nonzero,lin(0 0 9 9 / 0 #000000 / 1 fg):M0 0H9V9z",
            "fill=nonzero,lin(0,0,9,9 reflect m 2 0 0 2 0 0 / 0 fg@0 / .5 fg / 1 fg):M0 0H9V9z",
            "fill=nonzero,rad(5 5 0 5 5 4 repeat / 0 #fff00080 / 1 #000000),m 1 0 0 1 1 1:M0 0H9V9z",
        ] {
            assert_eq!(rejected(payload), None, "{payload}");
        }
    }

    #[test]
    fn whatever_breaks_the_grammar_is_malformed() {
        for payload in [
            "",
            "fill=nonzero,fg",
            "fill=nonzero,fg:",
            "fill=nonzero,fg:L1 1",
            "fill=nonzero,fg:M1. 1",
            "fill=nonzero,fg:M1 1,",
            "fill=nonzero,fg:M1,,1",
            "fill=nonzero,fg:M1 1L2",
            "fill=nonzero,fg:M1 1z2 2",
            "fill=nonzero,fg:M1 1X",
            "fill=nonzero,fg:M0 0A1 1 0 2 0 1 1",
            "fill=nonzero,fg:M1 1\tL2 2",
            "fill=winding,fg:M1 1",
            "fill=nonzero,red:M1 1",
            "fill=nonzero,#ff88:M1 1",
            "fill=nonzero,#+f8800:M1 1",
            "fill=nonzero,fg@2:M1 1",
            "fill=nonzero,fg,m 1 0 0 0 0 0:M1 1",
            "fill=nonzero,fg,m 0 0 0 0 0 0:M1 1",
            "fill=nonzero,fg,m 5000 0 0 1 0 0:M1 1",
            "stroke=0,fg:M1 1",
            "stroke=25,fg:M1 1",
            "stroke=1/butt/square,fg:M1 1",
            "stroke=1/round/round/round,fg:M1 1",
            "stroke=1/miter0.5,fg:M1 1",
            "clip=1,nonzero:M1 1",
            "clip=0,nonzero:M1 1|fill=nonzero,fg:M1 1",
            "clip=1,nonzero:M1 1|clip=1,nonzero:M1 1|fill=nonzero,fg:M1 1",
            "fill=nonzero,lin(0 0 1 1 / 0 fg):M1 1",
            "fill=nonzero,lin(0 0 1 1 / 1 fg / 0 fg):M1 1",
            "fill=nonzero,rad(0 0 -1 1 1 1 / 0 fg / 1 fg):M1 1",
            "fill=nonzero,lin(0 0 1 1 / 0 fg / 1 fg:M1 1",
        ] {
            assert_eq!(
                rejected(payload),
                Some(Rejection::MalformedPayload),
                "{payload}"
            );
        }
    }

    #[test]
    fn paths_past_the_limits_are_too_large() {
        let within = |count: usize| format!("fill=nonzero,fg:M1 1{}", "h0".repeat(count));
        assert_eq!(rejected(&within(2047)), None);
        let layers = |count: usize| vec!["fill=nonzero,fg:M1 1"; count].join("|");
        assert_eq!(rejected(&layers(128)), None);
        let stops = " / 1 fg".repeat(17);
        for payload in [
            within(2048),
            layers(129),
            "fill=nonzero,fg:M49 1".into(),
            "fill=nonzero,fg:M1 1e39".into(),
            "fill=nonzero,fg,m 3 0 0 3 0 0:M20 1"
                .replace(":M20 1,m 3 0 0 3 0 0", ",m 3 0 0 3 0 0:M20 1"),
            format!("fill=nonzero,fg:M0 0{}", "H24H0".repeat(33)),
            // The stroke's width counts for every segment.
            format!("stroke=24,fg:M1 1{}", "h0".repeat(64)),
            format!("fill=nonzero,lin(0 0 1 1{stops}):M1 1"),
        ] {
            assert_eq!(
                rejected(&payload),
                Some(Rejection::OutlineTooLarge),
                "{payload}"
            );
        }
    }

    #[test]
    fn the_shortest_decimal_of_the_largest_float_fits() {
        let number = |text| Scanner::new(text).number();
        assert_eq!(
            number("340282350000000000000000000000000000000"),
            Ok(f32::MAX)
        );
        assert_eq!(
            number("340282360000000000000000000000000000000"),
            Err(Rejection::OutlineTooLarge)
        );
    }
}
