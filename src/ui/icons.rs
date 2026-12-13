//! Retty's 24-unit line icons share a stroke and avoid symbol-font fallbacks.
use rune::{Color, El, Icon, icon};

macro_rules! line {
    ($name:ident, $path:literal) => {
        pub static $name: Icon = Icon {
            name: concat!("retty-", stringify!($name)),
            view: 24.0,
            body: concat!(
                r#"<path fill="none" stroke="currentColor" stroke-width="1.8" "#,
                r#"stroke-linecap="round" stroke-linejoin="round" d=""#,
                $path,
                r#""/>"#
            ),
        };
    };
}
line!(PLUS, "M5 12h14M12 5v14");
line!(CLOSE, "M6 6l12 12M18 6L6 18");
line!(DOWN, "M6 9l6 6 6-6");
line!(LEFT, "M15 6l-6 6 6 6");
line!(RIGHT, "M9 6l6 6-6 6");
line!(UP, "M6 15l6-6 6 6");
line!(
    SETTINGS,
    "M4 6h3m4 0h9M4 12h10m4 0h2M4 18h4m4 0h8M7 4v4h4V4zM14 10v4h4v-4zM8 16v4h4v-4z"
);
line!(
    SIDE,
    "M5 4h14q2 0 2 2v12q0 2-2 2H5q-2 0-2-2V6q0-2 2-2ZM9 4v16"
);
line!(
    TOOLS,
    "M5 4h14q2 0 2 2v12q0 2-2 2H5q-2 0-2-2V6q0-2 2-2ZM15 4v16"
);
line!(SPLIT, "M3 4h7v16H3zM14 4h7v16h-7z");
line!(PROMPT, "M4 5l7 7-7 7m8-1h8");
line!(
    INBOX,
    "M3 13l3-9h12l3 9v6a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1zM3 13h5l1 3h6l1-3h5"
);
line!(DOCUMENT, "M6 3h8l5 5v13H6zM14 3v6h5M9 13h7M9 17h4");
line!(IMPORT, "M12 3v12m-5-5 5 5 5-5M4 15v4q0 2 2 2h12q2 0 2-2v-4");
line!(COPY, "M9 9h11v12H9zM15 6V3H4v12h2");
line!(CHECK, "M4 12l5 5L20 6");
line!(
    PAGE,
    "M4 6q0-2 2-2h12q2 0 2 2v12q0 2-2 2H6q-2 0-2-2ZM4 9h16"
);
line!(FIND, "M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0M15 15l6 6");
line!(
    LINK,
    "M9 8l3-3a5 5 0 0 1 7 7l-3 3M15 16l-3 3a5 5 0 0 1-7-7l3-3M8 16l8-8"
);

pub fn symbol(i: &'static Icon, size: f32, color: Color) -> El {
    icon(i, size).color(color)
}
