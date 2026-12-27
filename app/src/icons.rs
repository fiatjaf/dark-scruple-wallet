//! Icons, as strokes on a 24 by 24 grid

use rune::{Color, El, Icon};

macro_rules! icons {
    ($($(#[$attr:meta])* $name:ident: $body:literal;)*) => {
        $($(#[$attr])* pub static $name: Icon = Icon {
            name: stringify!($name),
            view: 24.0,
            body: concat!(
                r#"<g fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">"#,
                $body,
                "</g>",
            ),
        };)*
    };
}

icons! {
    // An apothecary's scruple, ℈
    LOGO: r#"<path d="M7 6.5C8.3 4.4 10.300 3.500 12.500 3.500C17 3.500 19 7.500 19 12C19 16.500 17 20.500 12.500 20.500C10.300 20.500 8.300 19.600 7 17.500M9 12H19"/>"#;
    RECEIVE: r#"<path d="M18 6L6 18M6 8.500V18H15.500"/>"#;
    SEND: r#"<path d="M6 18L18 6M8.500 6H18V15.500"/>"#;
    SWAP: r#"<path d="M4 8.500H19M15 4.500L19 8.500L15 12.500M20 15.500H5M9 11.500L5 15.500L9 19.500"/>"#;
    #[cfg(feature = "swap")]
    LIGHTNING: r#"<path d="M13 3L5 13.500H11.500L10.500 21L19 10.200H12.500Z"/>"#;
    BACK: r#"<path d="M15 5L8 12L15 19"/>"#;
    NEXT: r#"<path d="M9 5L16 12L9 19"/>"#;
    MORE: r#"<path d="M5 12H5.010M12 12H12.010M19 12H19.010" stroke-width="3"/>"#;
    EYE: r#"<path d="M2.500 12C4.500 8 8 5.500 12 5.500C16 5.500 19.500 8 21.500 12C19.500 16 16 18.500 12 18.500C8 18.500 4.500 16 2.500 12Z"/><circle cx="12" cy="12" r="3"/>"#;
    EYE_OFF: r#"<path d="M9.500 5.900C10.300 5.600 11.100 5.500 12 5.500C16 5.500 19.500 8 21.500 12C20.900 13.200 20.100 14.300 19.200 15.200M6.300 7.200C4.700 8.300 3.400 10 2.500 12C4.500 16 8 18.500 12 18.500C13.700 18.500 15.200 18.100 16.600 17.300M4 4L20 20"/>"#;
    COPY: r#"<path d="M9 8H18C18.600 8 19 8.400 19 9V20C19 20.600 18.600 21 18 21H9C8.400 21 8 20.600 8 20V9C8 8.400 8.400 8 9 8ZM16 8V4.500C16 3.700 15.300 3 14.500 3H6.500C5.700 3 5 3.700 5 4.500V15.500C5 16.300 5.700 17 6.500 17H8"/>"#;
    SHARE: r#"<path d="M12 15V4M8 7.500L12 3.500L16 7.500M6 11H5V20H19V11H18"/>"#;
    REFRESH: r#"<path d="M20 5V10H15M4 19V14H9M19 10C17.900 7 15.200 5 12 5C9.300 5 6.900 6.400 5.500 8.500M5 14C6.100 17 8.800 19 12 19C14.700 19 17.100 17.600 18.500 15.500"/>"#;
    CHECK: r#"<path d="M5 12.500L10 17.500L19 7"/>"#;
    KEY: r#"<circle cx="8" cy="15" r="4.500"/><path d="M11.200 11.800L19.500 3.500M15.500 7.500L18.500 10.500"/>"#;
    SERVER: r#"<path d="M4 4.500H20V10.500H4ZM4 13.500H20V19.500H4ZM7.500 7.500H7.510M7.500 16.500H7.510"/>"#;
    TRASH: r#"<path d="M4 6.500H20M9 6V3.500H15V6M6 6.500L7 20.500H17L18 6.500M10 10.500V16.500M14 10.500V16.500"/>"#;
    INFO: r#"<circle cx="12" cy="12" r="9"/><path d="M12 11V16.500M12 7.500H12.010"/>"#;
    WARNING: r#"<path d="M12 3.500L21.500 20H2.500ZM12 10V14.500M12 17.200H12.010"/>"#;
    PICKAXE: r#"<path d="M4.500 20.500L14 9M7 5C11.500 3.500 17 6 20 12.500"/>"#;
}

pub fn icon(icon: &'static Icon, size: f32, color: Color) -> El {
    rune::icon(icon, size).color(color).a11y_hidden()
}
