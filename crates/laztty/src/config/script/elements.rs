//! Extra Rune elements for laztty's TSX runtime. Rune applies standard props
//! after the builder; only read the custom props that this node consumes.
use super::api::State;
use base64::{Engine, engine::general_purpose::STANDARD};
use laztty_render::{
    UiMedia,
    ui::{self, Color, El, Shape, SurfaceFit},
};
use rune_psychoscript::{HostNode, NodeArgs, ScriptOptions};
use std::{cell::RefCell, rc::Rc};

pub(super) fn register(mut options: ScriptOptions, state: &Rc<RefCell<State>>) -> ScriptOptions {
    options = options.shadows(Rc::new(|level, _| {
        let y = match level {
            "sm" => 1.,
            "md" => 3.,
            "lg" => 6.,
            _ => return None,
        };
        Some(vec![ui::Shadow {
            x: 0.,
            y,
            blur: y * 3.,
            spread: 0.,
            color: Color::BLACK.alpha(0.3),
            inset: false,
        }])
    }));
    for tag in [
        "icon", "svg", "image", "lottie", "rule", "hairline", "canvas", "rect", "circle", "line",
        "path",
    ] {
        let state = Rc::clone(state);
        let node = HostNode::new(tag, move |a| {
            let media = state.borrow().media.clone();
            let el = build(tag, a, &media)?;
            Ok(a.on_hover(a.on_press(el, "onPress"), "onHover"))
        })
        .props(|_| false);
        options = options.node(node);
    }
    options
}

fn number(a: &NodeArgs, name: &str, fallback: f32) -> Result<f32, String> {
    if a.get(name).is_none() {
        return Ok(fallback);
    }
    a.number(name)
        .filter(|n| n.is_finite() && n.abs() <= 65536.)
        .map(|n| n as f32)
        .ok_or_else(|| format!("{name} must be a finite number within ±65536"))
}

fn positive(a: &NodeArgs, name: &str, fallback: f32) -> Result<f32, String> {
    let n = number(a, name, fallback)?;
    if n <= 0. {
        return Err(format!("{name} must be positive"));
    }
    Ok(n)
}

fn source<'a>(a: &'a NodeArgs, name: &str) -> Result<&'a str, String> {
    a.string(name)
        .filter(|s| !s.is_empty() && s.len() <= 2 << 20)
        .ok_or_else(|| format!("{name} must be a non-empty string up to 2 MiB"))
}

fn color(a: &NodeArgs, name: &str) -> Result<Color, String> {
    if a.get(name).is_none() {
        return Ok(Color::WHITE);
    }
    a.color(name).ok_or_else(|| format!("invalid {name}"))
}

fn build(tag: &str, a: &mut NodeArgs, media: &UiMedia) -> Result<El, String> {
    if tag == "canvas" {
        let mut el = ui::el();
        for child in a.children.drain(..) {
            el = el.child(child.absolute(0., 0.));
        }
        return Ok(el);
    }
    if !a.children.is_empty() {
        return Err("unexpected children".into());
    }
    Ok(match tag {
        "hairline" => ui::hairline(color(a, "color")?),
        "rule" => ui::rule(positive(a, "thickness", 1.)?, color(a, "color")?),
        "icon" => {
            let src = source(a, "src")?;
            if src.len() > 65536 {
                return Err("icon exceeds 64 KiB".into());
            }
            ui::icon(media.icon(src)?, positive(a, "size", 16.)?).color(color(a, "color")?)
        }
        "svg" | "image" => {
            let src = source(a, "src")?;
            let size = positive(a, "size", 32.)?;
            let fit = match a.string("fit").unwrap_or("contain") {
                "contain" => SurfaceFit::Fit,
                "cover" => SurfaceFit::Fill,
                _ => return Err("fit must be contain or cover".into()),
            };
            let image = if tag == "svg" {
                media.image(src.as_bytes().into(), Some(size))?
            } else {
                let bytes = src
                    .split_once(",")
                    .filter(|(header, _)| {
                        matches!(
                            *header,
                            "data:image/png;base64"
                                | "data:image/jpeg;base64"
                                | "data:image/webp;base64"
                        )
                    })
                    .ok_or("src must be an imported image or PNG/JPEG/WebP data URL")?
                    .1;
                let bytes = STANDARD.decode(bytes).map_err(|e| e.to_string())?;
                media.image(bytes.into(), None)?
            };
            ui::el().size(size, size).pixels_fit(image.pixels(), fit)
        }
        "lottie" => {
            let control = media.player(source(a, "src")?)?;
            let size = positive(a, "size", 64.)?;
            control.set_looping(a.get("repeat").is_none() || a.flag("repeat"));
            control.set_speed(positive(a, "speed", 1.)?);
            if a.flag("paused") || a.reduced_motion() {
                control.pause();
            } else if !control.is_playing() && !control.is_completed() {
                control.play();
            }
            ui::lottie(&control).size(size, size)
        }
        _ => shape(tag, a)?,
    })
}

fn shape(tag: &str, a: &NodeArgs) -> Result<El, String> {
    let c = color(a, "color")?;
    let shape = Shape::new();
    let (shape, w, h) = match tag {
        "rect" => {
            let w = positive(a, "width", 16.)?;
            let h = positive(a, "height", 16.)?;
            let x = number(a, "x", 0.)?;
            let y = number(a, "y", 0.)?;
            (
                shape.rounded_rect([x, y, w, h], number(a, "r", 0.)?.max(0.), c),
                x + w,
                y + h,
            )
        }
        "circle" => {
            let r = positive(a, "r", 8.)?;
            let x = number(a, "cx", r)?;
            let y = number(a, "cy", r)?;
            (
                shape.rounded_rect([x - r, y - r, 2. * r, 2. * r], r, c),
                x + r,
                y + r,
            )
        }
        "line" => {
            let x1 = number(a, "x1", 0.)?;
            let y1 = number(a, "y1", 0.)?;
            let x2 = number(a, "x2", 16.)?;
            let y2 = number(a, "y2", 16.)?;
            let width = positive(a, "strokeWidth", 1.)?;
            (
                shape.line([x1, y1], [x2, y2], width, ui::LineCap::Round, c),
                x1.max(x2) + width,
                y1.max(y2) + width,
            )
        }
        "path" => {
            let d = source(a, "d")?;
            if d.len() > 65536 {
                return Err("path exceeds 64 KiB".into());
            }
            let shape = if a.get("strokeWidth").is_some() {
                shape.stroke_svg(d, positive(a, "strokeWidth", 1.)?, ui::LineCap::Round, c)
            } else {
                shape.fill_svg(d, c)
            };
            let size = positive(a, "size", 24.)?;
            (shape, size, size)
        }
        _ => unreachable!(),
    };
    Ok(ui::canvas(shape).size(w.max(1.), h.max(1.)))
}
