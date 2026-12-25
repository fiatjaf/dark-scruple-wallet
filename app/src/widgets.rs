//! What screens are made of

use rune::{
    Color, Curve, Cx, Cycle, Easing, El, Icon, ScrollSpec, Shape, TextEdit,
    Transition, Tx, col, el, row, text, text_input,
};

use crate::{icons, state::App, theme::*};

/// Text that wraps
pub fn paragraph(content: impl Into<String>, color: Color) -> El {
    text(content.into()).font(BODY).color(color).wrap().w_full()
}

pub fn small(content: impl Into<String>, color: Color) -> El {
    text(content.into())
        .font(SMALL)
        .color(color)
        .wrap()
        .w_full()
}

pub fn error(content: impl Into<String>) -> El {
    row()
        .key("error")
        .role("alert")
        .w_full()
        .padding(14.0)
        .gap(10.0)
        .radius(12.0)
        .fill(RUST_DEEP.alpha(0.45))
        .child(icons::icon(&icons::WARNING, 20.0, RUST))
        .child(
            text(content.into())
                .font(SMALL)
                .color(TEXT)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(0.0),
        )
}

fn button(label: &str, fill: Color, hover: Color, color: Color) -> El {
    row()
        .key(label.to_owned())
        .role("button")
        .label(label.to_owned())
        .focusable(true)
        .w_full()
        .h(52.0)
        .center()
        .radius(14.0)
        .fill(fill)
        .hover(hover)
        .press_scale(0.98)
        .child(
            text(label.to_owned())
                .font(STRONG)
                .color(color)
                .a11y_hidden(),
        )
}

pub fn primary(
    label: &str,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    button(label, TEXT, Color::WHITE, BG).on_press(on_press)
}

pub fn secondary(
    label: &str,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    button(label, SURFACE, SURFACE_HOVER, TEXT).on_press(on_press)
}

pub fn dangerous(
    label: &str,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    button(label, RUST_DEEP, RUST_DEEP.alpha(0.8), TEXT).on_press(on_press)
}

/// Instead of a button, while its work goes on
pub fn working(label: &str) -> El {
    row()
        .key("working")
        .role("status")
        .w_full()
        .h(52.0)
        .center()
        .gap(10.0)
        .radius(14.0)
        .fill(SURFACE)
        .child(spinner(18.0, VERDIGRIS))
        .child(text(label.to_owned()).font(STRONG).color(DIM))
}

pub fn spinner(size: f32, color: Color) -> El {
    const PULSE: Cycle = Cycle {
        period: 1.4,
        phase: 0.0,
        stops: &[(0.0, 1.0), (0.5, 0.25), (1.0, 1.0)],
        still: 1.0,
        fps: Cycle::DISPLAY_RATE,
    };
    icons::icon(&icons::LOGO, size, color)
        .key("spinner")
        .cycle(PULSE)
}

/// A round button that has only an icon
pub fn icon_button(
    icon: &'static Icon,
    label: &str,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    el().key(label.to_owned())
        .role("button")
        .label(label.to_owned())
        .focusable(true)
        .size(44.0, 44.0)
        .center()
        .radius(22.0)
        .hover(SURFACE)
        .press_scale(0.94)
        .on_press(on_press)
        .child(icons::icon(icon, 22.0, TEXT))
}

pub fn field(
    key: &'static str,
    label: &str,
    placeholder: &str,
    edit: &TextEdit,
    on_edit: impl for<'a> Fn(&'a mut App) -> &'a mut TextEdit + 'static,
) -> El {
    text_input(edit, BODY)
        .key(key)
        .label(label.to_owned())
        .single_line()
        .autocorrect(false)
        .autocapitalize(rune::Autocapitalize::None)
        .placeholder(placeholder.to_owned(), FAINT)
        .color(TEXT)
        .w_full()
        .h(50.0)
        .px(14.0)
        .py(14.0)
        .radius(12.0)
        .fill(SURFACE)
        .border(1.0, LINE)
        .on_edit(on_edit)
}

/// A field with its name above, and something at the right of the name
pub fn labelled(label: &str, action: Option<El>, field: El) -> El {
    col()
        .w_full()
        .gap(8.0)
        .child(
            row()
                .w_full()
                .h(20.0)
                .center_y()
                .justify_between()
                .child(text(label.to_owned()).font(SMALL).color(DIM))
                .children(action),
        )
        .child(field)
}

pub fn link(label: &str, on_press: impl Fn(&mut App, &mut Tx) + 'static) -> El {
    text(label.to_owned())
        .key(label.to_owned())
        .font(STRONG)
        .color(VERDIGRIS)
        .role("button")
        .label(label.to_owned())
        .focusable(true)
        .on_press(on_press)
}

pub fn card() -> El {
    col()
        .w_full()
        .padding(16.0)
        .gap(12.0)
        .radius(16.0)
        .fill(SURFACE)
}

/// A name and a value next to each other, or below if the value is long
pub fn fact(name: &str, value: impl Into<String>) -> El {
    let value = value.into();
    let is_long = value.len() > 30;
    let name = text(name.to_owned()).font(SMALL).color(DIM);
    if is_long {
        col().w_full().gap(4.0).child(name).child(
            text(value)
                .font(MONO)
                .color(TEXT)
                .wrap_anywhere()
                .w_full()
                .selectable(true),
        )
    } else {
        row()
            .w_full()
            .justify_between()
            .center_y()
            .gap(12.0)
            .child(name)
            .child(text(value).font(STRONG).color(TEXT).selectable(true))
    }
}

/// A row in a menu
pub fn menu_item(
    icon: &'static Icon,
    label: &str,
    detail: &str,
    color: Color,
    on_press: impl Fn(&mut App, &mut Tx) + 'static,
) -> El {
    let mut texts = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(text(label.to_owned()).font(STRONG).color(color));
    if !detail.is_empty() {
        texts = texts
            .child(text(detail.to_owned()).font(SMALL).color(DIM).max_lines(1));
    }
    row()
        .key(label.to_owned())
        .role("button")
        .label(label.to_owned())
        .focusable(true)
        .w_full()
        .min_h(64.0)
        .px(12.0)
        .py(10.0)
        .gap(14.0)
        .center_y()
        .radius(14.0)
        .hover(SURFACE)
        .on_press(on_press)
        .child(
            el().size(40.0, 40.0)
                .center()
                .radius(20.0)
                .fill(SURFACE)
                .child(icons::icon(icon, 20.0, color)),
        )
        .child(texts)
        .child(icons::icon(&icons::NEXT, 16.0, FAINT))
}

/// A QR code, dark on light, as scanners expect
pub fn qr(content: &str) -> El {
    /// What fits into a card on a narrow phone
    const MAX_SIZE: f32 = 288.0;
    const QUIET: f32 = 3.0;
    // Codes of capital letters are smaller, and invoices allow them
    let content = if content.starts_with("ln") {
        content.to_uppercase()
    } else {
        content.to_owned()
    };
    let level = qrcode::EcLevel::L;
    let Ok(code) = qrcode::QrCode::with_error_correction_level(content, level)
    else {
        return el();
    };
    let width = code.width();
    let modules = width as f32 + 2.0 * QUIET;
    let module = (MAX_SIZE / modules).min(6.0);
    let size = modules * module;
    // Horizontal runs, as neighbours that are drawn one by one leave seams
    let mut shape = Shape::new();
    let colors = code.to_colors();
    for (y, line) in colors.chunks(width).enumerate() {
        let mut x = 0;
        for run in line.chunk_by(|a, b| a == b) {
            if run[0] == qrcode::Color::Dark {
                shape = shape.rect(
                    [
                        (x as f32 + QUIET) * module,
                        (y as f32 + QUIET) * module,
                        run.len() as f32 * module,
                        module,
                    ],
                    BG,
                );
            }
            x += run.len();
        }
    }
    rune::canvas(shape)
        .key("qr")
        .label("QR code")
        .size(size, size)
        .radius(20.0)
        .fill(TEXT)
}

/// A screen with a title, content that scrolls, and buttons that stay
pub fn page(
    cx: &Cx<App>,
    title: &str,
    body: impl IntoIterator<Item = El>,
    actions: impl IntoIterator<Item = El>,
) -> El {
    let bar = row()
        .key("bar")
        .w_full()
        .h(56.0)
        .center_y()
        .gap(4.0)
        .px(8.0)
        .child(icon_button(&icons::BACK, "Back", |app, _| app.back()))
        .child(
            text(title.to_owned())
                .font(HEADING)
                .color(TEXT)
                .role("heading"),
        );
    let content = col()
        .key("content")
        .w_full()
        .gap(18.0)
        .px(EDGE)
        .pt(8.0)
        .pb(24.0)
        .children(body);
    let mut page = frame(cx).child(bar).child(
        col()
            .key("scroll")
            .w_full()
            .grow(1.0)
            .shrink()
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .child(content),
    );
    let actions: Vec<_> = actions.into_iter().collect();
    if !actions.is_empty() {
        page = page.child(
            col()
                .key("actions")
                .w_full()
                .gap(10.0)
                .px(EDGE)
                .pt(12.0)
                .pb(16.0)
                .children(actions),
        );
    }
    page
}

/// Fills the window, but keeps away from cameras, system bars and the keyboard
pub fn frame(cx: &Cx<App>) -> El {
    let [top, right, bottom, left] = cx.safe_area();
    col()
        .w_full()
        .h_full()
        .max_w(MAX_WIDTH)
        .pt(top)
        .pr(right)
        .pb(bottom.max(cx.keyboard_inset()))
        .pl(left)
}

pub fn centered(content: El) -> El {
    col().w_full().items_center().child(content)
}

pub fn fade() -> (Transition, Curve) {
    (Transition::opacity(), Curve::tween(0.16, Easing::EASE_OUT))
}
