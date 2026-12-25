//! Draws rustytsc's application icon and writes it as an SVG and as PNGs at the usual
//! icon sizes, from one description of its shapes:
//!
//! `bash scripts/cargo.sh run -p rustytsc-session --example make-icon -- data/icons`
//!
//! It writes `<dir>/io.github.hlalumiere.rustytsc.svg` and
//! `<dir>/hicolor/<N>x<N>/apps/io.github.hlalumiere.rustytsc.png`. The icon: a monitor
//! whose screen shows a window, with a dark red badge of two opposite arrows (a
//! connection to another computer).

use std::fmt::Write as _;
use std::path::Path;

const NAME: &str = "io.github.hlalumiere.rustytsc";
const SIZES: [u32; 10] = [16, 22, 24, 32, 48, 64, 96, 128, 256, 512];
/// The drawing's own units: a 256×256 square.
const UNITS: f64 = 256.0;

type Rgba = (u8, u8, u8, u8);

enum Fill {
    Solid(Rgba),
    /// Top to bottom.
    Vertical(Rgba, Rgba),
}

enum Shape {
    Rect { x: f64, y: f64, w: f64, h: f64, r: f64, fill: Fill },
    Circle { cx: f64, cy: f64, r: f64, fill: Fill, ring: Option<(f64, Rgba)> },
    /// An open path of straight lines, stroked with round ends and joins.
    Lines { points: Vec<(f64, f64)>, width: f64, color: Rgba },
}

fn shapes() -> Vec<Shape> {
    let frame = (0x26, 0x30, 0x3c, 0xff);
    let white = (0xff, 0xff, 0xff, 0xff);
    let dark_red = (0x7f, 0x1d, 0x1d, 0xff);
    vec![
        // The stand, then the monitor over it.
        Shape::Rect { x: 108.0, y: 186.0, w: 40.0, h: 30.0, r: 0.0, fill: Fill::Solid(frame) },
        Shape::Rect { x: 70.0, y: 210.0, w: 116.0, h: 16.0, r: 8.0, fill: Fill::Solid(frame) },
        Shape::Rect { x: 12.0, y: 30.0, w: 232.0, h: 162.0, r: 20.0, fill: Fill::Solid(frame) },
        Shape::Rect { x: 26.0, y: 44.0, w: 204.0, h: 134.0, r: 9.0, fill: Fill::Vertical((0xf8, 0x5b, 0x5b, 0xff), (0xc8, 0x1e, 0x1e, 0xff)) },
        // A window on the remote screen: title bar, then its body.
        Shape::Rect { x: 46.0, y: 64.0, w: 116.0, h: 80.0, r: 6.0, fill: Fill::Solid((0xff, 0xf3, 0xf3, 0xff)) },
        Shape::Rect { x: 46.0, y: 64.0, w: 116.0, h: 18.0, r: 6.0, fill: Fill::Solid((0xfb, 0xc4, 0xc4, 0xff)) },
        Shape::Rect { x: 46.0, y: 76.0, w: 116.0, h: 6.0, r: 0.0, fill: Fill::Solid((0xfb, 0xc4, 0xc4, 0xff)) },
        // The connection badge.
        Shape::Circle { cx: 194.0, cy: 174.0, r: 50.0, fill: Fill::Solid(dark_red), ring: Some((8.0, white)) },
        Shape::Lines { points: vec![(168.0, 160.0), (218.0, 160.0)], width: 10.0, color: white },
        Shape::Lines { points: vec![(204.0, 146.0), (218.0, 160.0), (204.0, 174.0)], width: 10.0, color: white },
        Shape::Lines { points: vec![(220.0, 190.0), (170.0, 190.0)], width: 10.0, color: white },
        Shape::Lines { points: vec![(184.0, 176.0), (170.0, 190.0), (184.0, 204.0)], width: 10.0, color: white },
    ]
}

fn hex(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", c.0, c.1, c.2)
}

fn svg(shapes: &[Shape]) -> String {
    let mut defs = String::new();
    let mut body = String::new();
    let paint = |fill: &Fill, defs: &mut String| match fill {
        Fill::Solid(c) => hex(*c),
        Fill::Vertical(top, bottom) => {
            let id = format!("g{}", defs.matches("<linearGradient").count());
            let _ = write!(defs, "<linearGradient id=\"{id}\" x1=\"0\" y1=\"0\" x2=\"0\" y2=\"1\"><stop offset=\"0\" stop-color=\"{}\"/><stop offset=\"1\" stop-color=\"{}\"/></linearGradient>", hex(*top), hex(*bottom));
            format!("url(#{id})")
        }
    };
    for s in shapes {
        match s {
            Shape::Rect { x, y, w, h, r, fill } => {
                let p = paint(fill, &mut defs);
                let _ = writeln!(body, "  <rect x=\"{x}\" y=\"{y}\" width=\"{w}\" height=\"{h}\" rx=\"{r}\" fill=\"{p}\"/>");
            }
            Shape::Circle { cx, cy, r, fill, ring } => {
                let p = paint(fill, &mut defs);
                let stroke = ring.map_or(String::new(), |(w, c)| format!(" stroke=\"{}\" stroke-width=\"{w}\"", hex(c)));
                let _ = writeln!(body, "  <circle cx=\"{cx}\" cy=\"{cy}\" r=\"{r}\" fill=\"{p}\"{stroke}/>");
            }
            Shape::Lines { points, width, color } => {
                let pts = points.iter().map(|(x, y)| format!("{x},{y}")).collect::<Vec<_>>().join(" ");
                let _ = writeln!(body, "  <polyline points=\"{pts}\" fill=\"none\" stroke=\"{}\" stroke-width=\"{width}\" stroke-linecap=\"round\" stroke-linejoin=\"round\"/>", hex(*color));
            }
        }
    }
    let defs = if defs.is_empty() { String::new() } else { format!("  <defs>{defs}</defs>\n") };
    format!("<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{UNITS}\" height=\"{UNITS}\" viewBox=\"0 0 {UNITS} {UNITS}\">\n{defs}{body}</svg>\n")
}

fn source(cr: &cairo::Context, fill: &Fill, y: f64, h: f64) {
    let f = |v: u8| f64::from(v) / 255.0;
    match fill {
        Fill::Solid(c) => cr.set_source_rgba(f(c.0), f(c.1), f(c.2), f(c.3)),
        Fill::Vertical(a, b) => {
            let g = cairo::LinearGradient::new(0.0, y, 0.0, y + h);
            g.add_color_stop_rgba(0.0, f(a.0), f(a.1), f(a.2), f(a.3));
            g.add_color_stop_rgba(1.0, f(b.0), f(b.1), f(b.2), f(b.3));
            let _ = cr.set_source(&g);
        }
    }
}

/// The icon at `size`×`size`, as straight (not premultiplied) RGBA.
fn render(shapes: &[Shape], size: u32) -> Vec<u8> {
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, size as i32, size as i32).expect("surface");
    {
        let cr = cairo::Context::new(&surface).expect("context");
        cr.scale(f64::from(size) / UNITS, f64::from(size) / UNITS);
        for s in shapes {
            match s {
                Shape::Rect { x, y, w, h, r, fill } => {
                    if *r > 0.0 {
                        cr.new_sub_path();
                        cr.arc(x + w - r, y + r, *r, -std::f64::consts::FRAC_PI_2, 0.0);
                        cr.arc(x + w - r, y + h - r, *r, 0.0, std::f64::consts::FRAC_PI_2);
                        cr.arc(x + r, y + h - r, *r, std::f64::consts::FRAC_PI_2, std::f64::consts::PI);
                        cr.arc(x + r, y + r, *r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
                        cr.close_path();
                    } else {
                        cr.rectangle(*x, *y, *w, *h);
                    }
                    source(&cr, fill, *y, *h);
                    let _ = cr.fill();
                }
                Shape::Circle { cx, cy, r, fill, ring } => {
                    cr.new_path();
                    cr.arc(*cx, *cy, *r, 0.0, std::f64::consts::TAU);
                    source(&cr, fill, cy - r, 2.0 * r);
                    let _ = cr.fill_preserve();
                    if let Some((w, c)) = ring {
                        source(&cr, &Fill::Solid(*c), 0.0, 0.0);
                        cr.set_line_width(*w);
                        let _ = cr.stroke();
                    }
                    cr.new_path();
                }
                Shape::Lines { points, width, color } => {
                    cr.new_path();
                    for (i, (x, y)) in points.iter().enumerate() {
                        if i == 0 {
                            cr.move_to(*x, *y);
                        } else {
                            cr.line_to(*x, *y);
                        }
                    }
                    cr.set_line_cap(cairo::LineCap::Round);
                    cr.set_line_join(cairo::LineJoin::Round);
                    cr.set_line_width(*width);
                    source(&cr, &Fill::Solid(*color), 0.0, 0.0);
                    let _ = cr.stroke();
                }
            }
        }
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().expect("pixels");
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for row in data.chunks(stride).take(size as usize) {
        for px in row[..size as usize * 4].chunks(4) {
            // Cairo's ARGB32 is native-endian premultiplied: B, G, R, A in memory here.
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            let un = |v: u8| if a == 0 { 0 } else { ((u32::from(v) * 255 + u32::from(a) / 2) / u32::from(a)).min(255) as u8 };
            out.extend_from_slice(&[un(r), un(g), un(b), a]);
        }
    }
    out
}

fn write_png(path: &Path, size: u32, rgba: &[u8]) -> std::io::Result<()> {
    std::fs::create_dir_all(path.parent().expect("a folder"))?;
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    let mut enc = png::Encoder::new(file, size, size);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    enc.write_header().and_then(|mut w| w.write_image_data(rgba)).map_err(std::io::Error::other)
}

fn main() -> std::io::Result<()> {
    let dir = std::env::args().nth(1).unwrap_or_else(|| "data/icons".into());
    let dir = Path::new(&dir);
    let shapes = shapes();
    std::fs::create_dir_all(dir)?;
    std::fs::write(dir.join(format!("{NAME}.svg")), svg(&shapes))?;
    for size in SIZES {
        let path = dir.join(format!("hicolor/{size}x{size}/apps/{NAME}.png"));
        write_png(&path, size, &render(&shapes, size))?;
        println!("{}", path.display());
    }
    Ok(())
}
