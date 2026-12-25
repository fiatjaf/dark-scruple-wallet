//! Colours, sizes and type. Nearly black green like a poison bottle, with
//! verdigris for what matters. There is no light theme.

use rune::{Color, tok::TextStyle};

/// Linear components, since conversions are not `const`
const fn linear(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

/// #0f1412
pub const BG: Color = linear(0.0048, 0.0070, 0.0060);
/// Cards, fields and secondary buttons: #1a211e
pub const SURFACE: Color = linear(0.0103, 0.0152, 0.0130);
/// #232c28
pub const SURFACE_HOVER: Color = linear(0.0168, 0.0252, 0.0212);
/// #2d3833
pub const LINE: Color = linear(0.0262, 0.0395, 0.0331);
/// #e9ece4
pub const TEXT: Color = linear(0.8148, 0.8388, 0.7758);
/// #98a39c
pub const DIM: Color = linear(0.3140, 0.3663, 0.3325);
/// #66716b
pub const FAINT: Color = linear(0.1329, 0.1651, 0.1470);
/// #62c9a9
pub const VERDIGRIS: Color = linear(0.1221, 0.5841, 0.3968);
/// #1f5a4c
pub const VERDIGRIS_DEEP: Color = linear(0.0137, 0.1022, 0.0723);
/// #e08562
pub const RUST: Color = linear(0.7454, 0.2346, 0.1221);
/// #743a26
pub const RUST_DEEP: Color = linear(0.1746, 0.0423, 0.0194);

pub const HUGE: TextStyle = TextStyle::new(40.0, 600.0).tracking(-1.0);
pub const TITLE: TextStyle = TextStyle::new(24.0, 600.0).tracking(-0.4);
pub const HEADING: TextStyle = TextStyle::new(17.0, 600.0);
pub const BODY: TextStyle = TextStyle::new(15.0, 400.0).lh(21.0);
pub const STRONG: TextStyle = TextStyle::new(15.0, 500.0).lh(21.0);
pub const SMALL: TextStyle = TextStyle::new(13.0, 400.0).lh(18.0);
pub const MONO: TextStyle = TextStyle::new(13.0, 400.0).mono().lh(19.0);

/// Around the content of every screen
pub const EDGE: f32 = 20.0;
/// Wider windows leave space at the sides
pub const MAX_WIDTH: f32 = 480.0;
