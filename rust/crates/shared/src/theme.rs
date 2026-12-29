//! Exact sRGB color tokens derived from `prototype/src/styles/tokens.css` (OKLCH -> sRGB).

#[derive(Clone, Copy, Debug)]
pub struct Rgba {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Rgba {
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> Self {
        Rgba { r, g, b, a }
    }
    pub const fn with_alpha(self, a: f32) -> Self {
        Rgba { a, ..self }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub is_dark: bool,
    pub app: Rgba,
    pub surface: Rgba,
    pub raised: Rgba,
    pub sunken: Rgba,
    pub hover: Rgba,
    pub press: Rgba,
    pub line_soft: Rgba,
    pub line: Rgba,
    pub line_strong: Rgba,
    pub bar_bg: Rgba,
    pub bar_border: Rgba,
    pub pop_border: Rgba,
    pub fg: Rgba,
    pub fg2: Rgba,
    pub fg3: Rgba,
    pub fg4: Rgba,
    pub accent: Rgba,
    pub accent_soft: Rgba,
    pub accent_text: Rgba,
    pub on_accent: Rgba,
    pub danger: Rgba,
    pub danger_soft: Rgba,
    pub danger_text: Rgba,
    pub warning: Rgba,
    pub warning_soft: Rgba,
    pub warning_text: Rgba,
    pub success: Rgba,
    pub skel: Rgba,
    pub bar_weight: u32,
}

pub const LIGHT: Palette = Palette {
    is_dark: false,
    app: Rgba::new(0.9616, 0.9681, 0.9752, 1.0),
    surface: Rgba::new(1.0, 1.0, 1.0, 1.0),
    raised: Rgba::new(1.0, 1.0, 1.0, 1.0),
    sunken: Rgba::new(0.9427, 0.9514, 0.9609, 1.0),
    hover: Rgba::new(0.1503, 0.1833, 0.2183, 0.05),
    press: Rgba::new(0.1503, 0.1833, 0.2183, 0.085),
    line_soft: Rgba::new(0.1503, 0.1833, 0.2183, 0.07),
    line: Rgba::new(0.1503, 0.1833, 0.2183, 0.11),
    line_strong: Rgba::new(0.1503, 0.1833, 0.2183, 0.19),
    bar_bg: Rgba::new(0.9897, 0.9941, 0.9988, 1.0),
    bar_border: Rgba::new(0.1035, 0.1352, 0.1686, 0.14),
    pop_border: Rgba::new(0.1035, 0.1352, 0.1686, 0.08),
    fg: Rgba::new(0.106, 0.1247, 0.1445, 1.0),
    fg2: Rgba::new(0.3152, 0.3369, 0.3602, 1.0),
    fg3: Rgba::new(0.4626, 0.4818, 0.5025, 1.0),
    fg4: Rgba::new(0.6188, 0.635, 0.6524, 1.0),
    accent: Rgba::new(0.0, 0.5365, 0.4274, 1.0),
    accent_soft: Rgba::new(0.0, 0.5365, 0.4274, 0.12),
    accent_text: Rgba::new(0.0, 0.4248, 0.3305, 1.0),
    on_accent: Rgba::new(0.9868, 0.9868, 0.9868, 1.0),
    danger: Rgba::new(0.8288, 0.2322, 0.2111, 1.0),
    danger_soft: Rgba::new(0.8288, 0.2322, 0.2111, 0.08),
    danger_text: Rgba::new(0.7304, 0.1701, 0.1587, 1.0),
    warning: Rgba::new(0.8755, 0.5696, 0.1004, 1.0),
    warning_soft: Rgba::new(0.8755, 0.5696, 0.1004, 0.13),
    warning_text: Rgba::new(0.5536, 0.3284, 0.0219, 1.0),
    success: Rgba::new(0.1673, 0.5869, 0.4036, 1.0),
    skel: Rgba::new(0.1503, 0.1833, 0.2183, 0.06),
    bar_weight: 500,
};

pub const DARK: Palette = Palette {
    is_dark: true,
    app: Rgba::new(0.0698, 0.0786, 0.0879, 1.0),
    surface: Rgba::new(0.0993, 0.11, 0.1214, 1.0),
    raised: Rgba::new(0.1267, 0.1377, 0.1495, 1.0),
    sunken: Rgba::new(0.0528, 0.0613, 0.0705, 1.0),
    hover: Rgba::new(0.942, 0.9638, 0.9874, 0.055),
    press: Rgba::new(0.942, 0.9638, 0.9874, 0.09),
    line_soft: Rgba::new(0.942, 0.9638, 0.9874, 0.06),
    line: Rgba::new(0.942, 0.9638, 0.9874, 0.095),
    line_strong: Rgba::new(0.942, 0.9638, 0.9874, 0.16),
    bar_bg: Rgba::new(0.1221, 0.133, 0.1448, 1.0),
    bar_border: Rgba::new(0.942, 0.9638, 0.9874, 0.16),
    pop_border: Rgba::new(0.942, 0.9638, 0.9874, 0.09),
    fg: Rgba::new(0.9188, 0.9296, 0.9413, 1.0),
    fg2: Rgba::new(0.6919, 0.7084, 0.7262, 1.0),
    fg3: Rgba::new(0.5005, 0.516, 0.5328, 1.0),
    fg4: Rgba::new(0.354, 0.3686, 0.3844, 1.0),
    accent: Rgba::new(0.2471, 0.6828, 0.5665, 1.0),
    accent_soft: Rgba::new(0.2471, 0.6828, 0.5665, 0.17),
    accent_text: Rgba::new(0.4301, 0.8015, 0.6903, 1.0),
    on_accent: Rgba::new(0.0224, 0.1036, 0.0801, 1.0),
    danger: Rgba::new(0.9086, 0.376, 0.356, 1.0),
    danger_soft: Rgba::new(0.9086, 0.376, 0.356, 0.13),
    danger_text: Rgba::new(0.962, 0.5466, 0.5166, 1.0),
    warning: Rgba::new(0.9221, 0.663, 0.2536, 1.0),
    warning_soft: Rgba::new(0.9221, 0.663, 0.2536, 0.12),
    warning_text: Rgba::new(0.929, 0.7508, 0.443, 1.0),
    success: Rgba::new(0.2686, 0.7169, 0.5101, 1.0),
    skel: Rgba::new(0.942, 0.9638, 0.9874, 0.06),
    bar_weight: 450,
};

pub fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}
