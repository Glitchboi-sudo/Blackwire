//! Catálogo de temas portado de frontend/themes.js (fase 6).
//! Cada tema preserva la paleta completa de la GUI web; los colores que egui
//! no usa directamente quedan en el struct para widgets/tabs.

use egui::Color32;

pub struct Theme {
    pub name: &'static str,
    pub dark: bool,
    /// Raíz de la app (canvas central).
    pub bg: Color32,
    /// Fondo de paneles.
    pub bg2: Color32,
    /// Fondo elevado (tarjetas, inputs).
    #[allow(dead_code)]
    pub bg3: Color32,
    /// Hover / superficie resaltada.
    pub bgh: Color32,
    /// Bordes.
    pub brd: Color32,
    pub txt: Color32,
    #[allow(dead_code)]
    pub txt2: Color32,
    #[allow(dead_code)]
    pub txt3: Color32,
    /// Acento (selección e hyperlinks).
    pub accent: Color32,
    #[allow(dead_code)]
    pub green: Color32,
    #[allow(dead_code)]
    pub red: Color32,
    #[allow(dead_code)]
    pub orange: Color32,
    #[allow(dead_code)]
    pub purple: Color32,
    #[allow(dead_code)]
    pub cyan: Color32,
}

const fn c(hex: u32) -> Color32 {
    Color32::from_rgb(
        ((hex >> 16) & 0xff) as u8,
        ((hex >> 8) & 0xff) as u8,
        (hex & 0xff) as u8,
    )
}

#[allow(clippy::too_many_arguments)]
const fn t(
    name: &'static str,
    dark: bool,
    bg: u32,
    bg2: u32,
    bg3: u32,
    bgh: u32,
    brd: u32,
    txt: u32,
    txt2: u32,
    txt3: u32,
    blue: u32,
    green: u32,
    red: u32,
    orange: u32,
    purple: u32,
    cyan: u32,
) -> Theme {
    Theme {
        name,
        dark,
        bg: c(bg),
        bg2: c(bg2),
        bg3: c(bg3),
        bgh: c(bgh),
        brd: c(brd),
        txt: c(txt),
        txt2: c(txt2),
        txt3: c(txt3),
        accent: c(blue),
        green: c(green),
        red: c(red),
        orange: c(orange),
        purple: c(purple),
        cyan: c(cyan),
    }
}

pub const THEMES: &[Theme] = &[
    t(
        "GitHub Dark", true, 0x0d1117, 0x010409, 0x161b22, 0x21262d, 0x30363d, 0xe6edf3,
        0xc9d1d9, 0x8b949e, 0x58a6ff, 0x3fb950, 0xf85149, 0xd29922, 0xbc8cff, 0x56d4dd,
    ),
    t(
        "Dracula", true, 0x282a36, 0x21222c, 0x343746, 0x44475a, 0x44475a, 0xf8f8f2,
        0xc0c3cf, 0x6272a4, 0xbd93f9, 0x50fa7b, 0xff5555, 0xffb86c, 0xff79c6, 0x8be9fd,
    ),
    t(
        "Nord", true, 0x2e3440, 0x272c36, 0x3b4252, 0x434c5e, 0x4c566a, 0xeceff4, 0xd8dee9,
        0x7b8494, 0x88c0d0, 0xa3be8c, 0xbf616a, 0xd08770, 0xb48ead, 0x8fbcbb,
    ),
    t(
        "Tokyo Night", true, 0x1a1b26, 0x16161e, 0x24283b, 0x2f334d, 0x3b4261, 0xc0caf5,
        0xa9b1d6, 0x565f89, 0x7aa2f7, 0x9ece6a, 0xf7768e, 0xff9e64, 0xbb9af7, 0x7dcfff,
    ),
    t(
        "Catppuccin Mocha", true, 0x1e1e2e, 0x181825, 0x313244, 0x45475a, 0x45475a,
        0xcdd6f4, 0xbac2de, 0x7f849c, 0x89b4fa, 0xa6e3a1, 0xf38ba8, 0xfab387, 0xcba6f7,
        0x94e2d5,
    ),
    t(
        "One Dark", true, 0x282c34, 0x21252b, 0x2c313a, 0x3b4048, 0x3e4451, 0xc8ccd4,
        0xabb2bf, 0x5c6370, 0x61afef, 0x98c379, 0xe06c75, 0xd19a66, 0xc678dd, 0x56b6c2,
    ),
    t(
        "Monokai", true, 0x272822, 0x1f201b, 0x32332c, 0x3e3d32, 0x49483e, 0xf8f8f2,
        0xcfcfc2, 0x75715e, 0x66d9ef, 0xa6e22e, 0xf92672, 0xfd971f, 0xae81ff, 0x66d9ef,
    ),
    t(
        "Gruvbox Dark", true, 0x282828, 0x1d2021, 0x3c3836, 0x504945, 0x504945, 0xebdbb2,
        0xd5c4a1, 0x928374, 0x83a598, 0xb8bb26, 0xfb4934, 0xfe8019, 0xd3869b, 0x8ec07c,
    ),
    t(
        "Solarized Dark", true, 0x002b36, 0x01242e, 0x073642, 0x0a4451, 0x0a4451, 0x93a1a1,
        0x839496, 0x586e75, 0x268bd2, 0x859900, 0xdc322f, 0xcb4b16, 0x6c71c4, 0x2aa198,
    ),
    t(
        "Rosé Pine", true, 0x191724, 0x1f1d2e, 0x26233a, 0x2a273f, 0x403d52, 0xe0def4,
        0xc8c5dd, 0x6e6a86, 0x3e8fb0, 0x5faaa0, 0xeb6f92, 0xf6c177, 0xc4a7e7, 0x9ccfd8,
    ),
    t(
        "Everforest", true, 0x2d353b, 0x272e33, 0x343f44, 0x3d484d, 0x475258, 0xd3c6aa,
        0xbeb499, 0x859289, 0x7fbbb3, 0xa7c080, 0xe67e80, 0xe69875, 0xd699b6, 0x83c092,
    ),
    t(
        "Night Owl", true, 0x011627, 0x010e1a, 0x0b2942, 0x1d3b53, 0x1d3b53, 0xd6deeb,
        0xa5b3c9, 0x637777, 0x82aaff, 0xaddb67, 0xef5350, 0xf78c6c, 0xc792ea, 0x7fdbca,
    ),
    t(
        "Ayu Dark", true, 0x0d1017, 0x0b0e14, 0x131721, 0x1b1f2b, 0x1f2430, 0xbfbdb6,
        0x9a9791, 0x565b66, 0x59c2ff, 0xaad94c, 0xf26d78, 0xffb454, 0xd2a6ff, 0x95e6cb,
    ),
    t(
        "Cobalt2", true, 0x193549, 0x122738, 0x1e415e, 0x234e6d, 0x0d3a58, 0xffffff,
        0xaabfd0, 0x627e97, 0x3b8eea, 0x3ad900, 0xff628c, 0xffc600, 0xfb94ff, 0x80fcff,
    ),
    t(
        "GitHub Light", false, 0xffffff, 0xf6f8fa, 0xeaeef2, 0xeef1f4, 0xd0d7de, 0x1f2328,
        0x57606a, 0x8c959f, 0x0969da, 0x1a7f37, 0xcf222e, 0xbc4c00, 0x8250df, 0x1b7c83,
    ),
    t(
        "Solarized Light", false, 0xfdf6e3, 0xeee8d5, 0xe7e0cc, 0xdcd5c0, 0xd8d0bb,
        0x586e75, 0x657b83, 0x93a1a1, 0x268bd2, 0x859900, 0xdc322f, 0xcb4b16, 0x6c71c4,
        0x2aa198,
    ),
    t(
        "Kervoid", true, 0x000000, 0x050505, 0x0d0d0d, 0x161616, 0x262626, 0xffffff,
        0xb0b0b0, 0x6e6e6e, 0xff1744, 0x00e676, 0xff1744, 0xffab00, 0xff4081, 0xff5c77,
    ),
];

pub const DEFAULT_THEME: usize = 0; // GitHub Dark

/// Aplica un tema al contexto. Mantiene los defaults de spacing del resto de
/// la app (item_spacing 8x6) para no romper layouts existentes.
pub fn apply(ctx: &egui::Context, theme: &Theme) {
    let mut visuals = if theme.dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.window_fill = theme.bg2;
    visuals.panel_fill = theme.bg2;
    visuals.extreme_bg_color = theme.bg;
    visuals.faint_bg_color = theme.bgh;
    visuals.selection.bg_fill = theme.accent.gamma_multiply(if theme.dark { 0.35 } else { 0.30 });
    visuals.selection.stroke.color = theme.txt;
    visuals.hyperlink_color = theme.accent;
    visuals.window_stroke.color = theme.brd;
    visuals.widgets.noninteractive.fg_stroke.color = theme.txt;
    visuals.widgets.noninteractive.bg_stroke.color = theme.brd;
    visuals.widgets.inactive.fg_stroke.color = theme.txt2;
    visuals.widgets.inactive.bg_stroke.color = theme.brd;
    visuals.widgets.hovered.bg_fill = theme.bgh;
    visuals.widgets.hovered.fg_stroke.color = theme.txt;
    visuals.widgets.active.bg_fill = theme.bg3;

    // Esquinas rectas (sin redondeo) en widgets, ventanas y menús.
    let zero = egui::CornerRadius::ZERO;
    visuals.window_corner_radius = zero;
    visuals.menu_corner_radius = zero;
    visuals.widgets.noninteractive.corner_radius = zero;
    visuals.widgets.inactive.corner_radius = zero;
    visuals.widgets.hovered.corner_radius = zero;
    visuals.widgets.active.corner_radius = zero;
    visuals.widgets.open.corner_radius = zero;

    ctx.all_styles_mut(|style| {
        style.visuals = visuals.clone();
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        // Zona de agarre más ancha para redimensionar paneles con el mouse.
        style.interaction.resize_grab_radius_side = 6.0;
        style.spacing.button_padding = egui::vec2(8.0, 3.0);
        use egui::TextStyle::*;
        for (ts, size) in [(Small, 11.0), (Body, 13.5), (Monospace, 12.5), (Button, 13.5), (Heading, 19.0)] {
            if let Some(f) = style.text_styles.get_mut(&ts) {
                f.size = size;
            }
        }
    });
}

/// Color por clase de status HTTP (igual que la GUI web).
pub fn status_color(status: i64) -> egui::Color32 {
    match status {
        200..=299 => egui::Color32::from_rgb(0x3f, 0xb9, 0x50),
        300..=399 => egui::Color32::from_rgb(0x58, 0xa6, 0xff),
        400..=499 => egui::Color32::from_rgb(0xd2, 0x99, 0x22),
        500..=599 => egui::Color32::from_rgb(0xf8, 0x51, 0x49),
        _ => egui::Color32::GRAY,
    }
}

pub fn method_color(method: &str) -> egui::Color32 {
    match method {
        "GET" => egui::Color32::from_rgb(0x58, 0xa6, 0xff),
        "POST" => egui::Color32::from_rgb(0x3f, 0xb9, 0x50),
        "PUT" | "PATCH" => egui::Color32::from_rgb(0xd2, 0x99, 0x22),
        "DELETE" => egui::Color32::from_rgb(0xf8, 0x51, 0x49),
        _ => egui::Color32::from_rgb(0x8b, 0x94, 0x9e),
    }
}


/// Densidades de `themes.py`: (clave, etiqueta, escala de texto y espacios).
pub const DENSITIES: &[(&str, &str, f32)] = &[
    ("compact", "Compact", 0.88),
    ("comfortable", "Comfortable", 1.0),
    ("spacious", "Spacious", 1.12),
];

/// Escala el estilo del contexto; una clave desconocida equivale a la normal.
pub fn apply_density(ctx: &egui::Context, key: &str) {
    let factor = DENSITIES.iter().find(|d| d.0 == key).map_or(1.0, |d| d.2);
    ctx.all_styles_mut(|style| {
        use egui::TextStyle::*;
        for (ts, base) in [
            (Small, 10.0), (Body, 13.0), (Monospace, 12.0),
            (Button, 13.0), (Heading, 19.0),
        ] {
            if let Some(font) = style.text_styles.get_mut(&ts) {
                font.size = base * factor;
            }
        }
        style.spacing.item_spacing = egui::vec2(8.0 * factor, 6.0 * factor);
        style.spacing.button_padding = egui::vec2(8.0 * factor, 3.0 * factor);
    });
}


/// Instala DejaVu como fallback (flechitas, ▶ ■ ● ○ ✕ ★ etc. que la fuente por
/// defecto de egui no trae) sin tocar las fuentes base.
pub fn install_fonts(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "dejavu".into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
            "../fonts/DejaVuSans.ttf"
        ))),
    );
    fonts.font_data.insert(
        "dejavu_mono".into(),
        std::sync::Arc::new(egui::FontData::from_static(include_bytes!(
            "../fonts/DejaVuSansMono.ttf"
        ))),
    );
    if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
        list.push("dejavu".into());
    }
    if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
        list.push("dejavu_mono".into());
    }
    ctx.set_fonts(fonts);
}


static CURRENT_INDEX: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(DEFAULT_THEME);

/// Índice del tema activo (lo consultan los widgets que colorean por tema).
pub fn current_index() -> usize {
    CURRENT_INDEX.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn set_current_index(i: usize) {
    CURRENT_INDEX.store(
        i.min(THEMES.len().saturating_sub(1)),
        std::sync::atomic::Ordering::Relaxed,
    );
}

pub fn current() -> &'static Theme {
    &THEMES[current_index()]
}
