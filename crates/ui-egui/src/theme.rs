// Modified from upstream by Bluetwinklez (renamed for Lantern); see NOTICE.
//! Design tokens (UI3 light and dark) and fonts.

use std::sync::{Arc, OnceLock};

use egui::{Color32, Context, FontData, FontDefinitions, FontFamily, FontId, Stroke, TextStyle, Visuals};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tokens {
    pub dark: bool,
    pub bg: Color32,
    pub panel: Color32,
    pub canvas: Color32,
    pub border: Color32,
    pub border_strong: Color32,
    pub text: Color32,
    pub text_secondary: Color32,
    /// Dim text: disabled controls, placeholders, hints. At least 3:1 against the panels, fields
    /// and selected rows, yet dimmer than `text_secondary`.
    pub text_tertiary: Color32,
    pub icon: Color32,
    pub icon_secondary: Color32,
    pub hover: Color32,
    pub pressed: Color32,
    pub field: Color32,
    pub field_hover_border: Color32,
    pub accent: Color32,
    pub accent_hover: Color32,
    pub accent_on: Color32,
    pub accent_text: Color32,
    pub selected_row: Color32,
    pub selected_row_child: Color32,
    /// Component, variant and instance names and icons in the panels: at least 4.5:1 (WCAG AA
    /// for text) on the panel, on a hovered row and on `component_row`. The canvas keeps
    /// [`COMPONENT`] for its outlines and labels.
    pub component: Color32,
    /// A selected component's row in the Layers panel.
    pub component_row: Color32,
    /// The rows inside a selected component: a tone of its row (`selected_row_child` is the plain
    /// selection's).
    pub component_row_child: Color32,
    pub danger: Color32,
    pub success: Color32,
    pub warning: Color32,
    pub guide: Color32,
    /// Auto layout padding grips on the canvas.
    pub padding_grip: Color32,
    /// Contrasting edge around padding grips, including their dimmed state.
    pub padding_grip_border: Color32,
    pub tab_bar: Color32,
    pub tab_active: Color32,
    pub shadow: Color32,
    pub menu: Color32,
    pub menu_text: Color32,
    pub menu_hover: Color32,
    pub menu_dim: Color32,
    /// The ring around the control with the keyboard (keyboard navigation): at least 3:1 against
    /// the panels and the canvas.
    pub focus: Color32,
}

/// Lantern Fig's brand green for solid surfaces.
pub const BRAND: Color32 = Color32::from_rgb(0x02, 0xDA, 0x96);
/// Contrast-safe green for thin selection outlines and white-on-green labels.
/// It reaches 4.5:1 on white and 3:1 on the dark canvas.
pub const ACCENT: Color32 = Color32::from_rgb(0x00, 0x87, 0x5F);
/// Ink on the bright green brand surface (white would not have enough contrast).
pub const ACCENT_ON: Color32 = Color32::from_rgb(0x07, 0x35, 0x2A);
/// Id of the canvas overlays' green for this frame ([`set_canvas_page`]).
const CANVAS_ACCENT: &str = "lantern-fig-canvas-accent";

/// Remember the page colour the canvas shows. Its overlays (outlines, handles, arrows) take
/// whichever green contrasts more with it: the bright one on a dark page, the darker on a light one.
pub fn set_canvas_page(ctx: &Context, page: Color32) {
    let pick = if c(BRAND).contrast(c(page)) > c(ACCENT).contrast(c(page)) { BRAND } else { ACCENT };
    ctx.data_mut(|d| d.insert_temp(egui::Id::unique(CANVAS_ACCENT), pick));
}

/// `x` (opaque) as a document colour, for its contrast with another.
fn c(x: Color32) -> lantern_fig_color::Color {
    lantern_fig_color::Color::new(f32::from(x.r()) / 255.0, f32::from(x.g()) / 255.0, f32::from(x.b()) / 255.0, 1.0)
}

/// The green for overlays drawn on the page ([`set_canvas_page`]); [`ACCENT`] before a page shows.
pub fn canvas_accent(ctx: &Context) -> Color32 {
    ctx.data(|d| d.get_temp(egui::Id::unique(CANVAS_ACCENT))).unwrap_or(ACCENT)
}

/// A fill under white text: the darker green stands in for the bright one.
pub fn under_white(c: Color32) -> Color32 {
    if c == BRAND { ACCENT } else { c }
}

/// An AI agent attached over MCP: its avatar and the outline of the layers it works on (none of
/// the people colours, so it never looks like someone in a live session).
pub const AGENT: Color32 = Color32::from_rgb(0xF5, 0x9E, 0x0B);

pub const COMPONENT: Color32 = Color32::from_rgb(0x97, 0x47, 0xFF);
/// Handoff status badges (white text on these, in both themes).
pub const DEV_READY: Color32 = Color32::from_rgb(0x08, 0x7D, 0x4F);
pub const DEV_CHANGED: Color32 = Color32::from_rgb(0xA7, 0x5B, 0x00);
pub const DEV_COMPLETED: Color32 = Color32::from_rgb(0x6E, 0x6E, 0x73);

impl Tokens {
    pub fn light() -> Self {
        Self {
            dark: false,
            bg: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            panel: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            canvas: Color32::from_rgb(0xF5, 0xF5, 0xF5),
            border: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            border_strong: Color32::from_rgb(0xD9, 0xD9, 0xD9),
            text: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            // 7.2:1 or more on every row it lands on, so dim text below it can still pass AA.
            text_secondary: Color32::from_rgb(0x4D, 0x4D, 0x4D),
            // Dim text: 4.88:1 on the selected component row (#F1E9FF, the tightest of the
            // rows it lands on), 4.5:1 or more everywhere: WCAG AA, still dimmer than secondary text.
            text_tertiary: Color32::from_rgb(0x66, 0x66, 0x66),
            icon: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            icon_secondary: Color32::from_rgb(0x75, 0x75, 0x75),
            hover: Color32::from_rgb(0xF5, 0xF5, 0xF5),
            pressed: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            field: Color32::from_rgb(0xF5, 0xF5, 0xF5),
            field_hover_border: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            accent: BRAND,
            accent_hover: Color32::from_rgb(0x00, 0xAD, 0x78),
            accent_on: ACCENT_ON,
            // Darker green keeps links and labels legible on white and selected rows.
            accent_text: Color32::from_rgb(0x00, 0x7A, 0x56),
            selected_row: Color32::from_rgb(0xE0, 0xFB, 0xF1),
            selected_row_child: Color32::from_rgb(0xF1, 0xFC, 0xF7),
            // A shade darker than the canvas purple: 5.5:1 on white, 4.7:1 on the selected
            // component row and 5.0:1 on a hovered row (the canvas purple reaches 3.8:1 and 4.1:1).
            component: Color32::from_rgb(0x86, 0x38, 0xF0),
            component_row: Color32::from_rgb(0xF1, 0xE9, 0xFF),
            component_row_child: Color32::from_rgb(0xF8, 0xF4, 0xFF),
            danger: Color32::from_rgb(0xF2, 0x48, 0x22),
            success: DEV_READY,
            warning: Color32::from_rgb(0xFF, 0xCD, 0x29),
            guide: Color32::from_rgb(0xF2, 0x48, 0x22),
            padding_grip: Color32::from_rgb(0xF2, 0x48, 0x8C),
            padding_grip_border: Color32::WHITE,
            tab_bar: Color32::from_rgb(0xE8, 0xE8, 0xE8),
            tab_active: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            shadow: Color32::from_black_alpha(40),
            menu: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            menu_text: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            menu_hover: ACCENT,
            menu_dim: Color32::from_rgb(0x9A, 0x9A, 0x9A),
            focus: Color32::from_rgb(0x00, 0x7A, 0x56),
        }
    }

    pub fn dark() -> Self {
        Self {
            dark: true,
            bg: Color32::from_rgb(0x2C, 0x2C, 0x2C),
            panel: Color32::from_rgb(0x2C, 0x2C, 0x2C),
            canvas: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            border: Color32::from_rgb(0x44, 0x44, 0x44),
            border_strong: Color32::from_rgb(0x55, 0x55, 0x55),
            text: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            text_secondary: Color32::from_rgb(0xCC, 0xCC, 0xCC),
            // 4.9:1 on the selected row (#164236), the tightest; secondary stays brighter.
            text_tertiary: Color32::from_rgb(0xAB, 0xAB, 0xAB),
            icon: Color32::from_rgb(0xF5, 0xF5, 0xF5),
            icon_secondary: Color32::from_rgb(0xB3, 0xB3, 0xB3),
            hover: Color32::from_rgb(0x38, 0x38, 0x38),
            pressed: Color32::from_rgb(0x44, 0x44, 0x44),
            field: Color32::from_rgb(0x38, 0x38, 0x38),
            field_hover_border: Color32::from_rgb(0x4D, 0x4D, 0x4D),
            accent: BRAND,
            accent_hover: Color32::from_rgb(0x52, 0xE9, 0xB7),
            accent_on: ACCENT_ON,
            accent_text: Color32::from_rgb(0x52, 0xE9, 0xB7),
            selected_row: Color32::from_rgb(0x16, 0x42, 0x36),
            selected_row_child: Color32::from_rgb(0x12, 0x37, 0x2D),
            // 5.4:1 on the panel, 4.6:1 on the selected component row, 4.5:1 on a hovered row
            // (the canvas purple reaches 3.1:1 and 2.7:1, #1903).
            component: Color32::from_rgb(0xD2, 0x7C, 0xFF),
            component_row: Color32::from_rgb(0x3E, 0x30, 0x52),
            component_row_child: Color32::from_rgb(0x36, 0x2B, 0x47),
            danger: Color32::from_rgb(0xF2, 0x48, 0x22),
            success: DEV_READY,
            warning: Color32::from_rgb(0xFF, 0xCD, 0x29),
            guide: Color32::from_rgb(0xF2, 0x48, 0x22),
            padding_grip: Color32::from_rgb(0xF2, 0x48, 0x8C),
            padding_grip_border: Color32::WHITE,
            tab_bar: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            tab_active: Color32::from_rgb(0x2C, 0x2C, 0x2C),
            shadow: Color32::from_black_alpha(90),
            menu: Color32::from_rgb(0x1E, 0x1E, 0x1E),
            menu_text: Color32::from_rgb(0xFF, 0xFF, 0xFF),
            menu_hover: ACCENT,
            menu_dim: Color32::from_rgb(0x9A, 0x9A, 0x9A),
            focus: BRAND,
        }
    }

    /// The interface's tokens: the dark or light theme, in high contrast when asked for.
    pub fn of(dark: bool, high_contrast: bool) -> Self {
        match (dark, high_contrast) {
            (false, false) => Self::light(),
            (true, false) => Self::dark(),
            (false, true) => Self::light_high_contrast(),
            (true, true) => Self::dark_high_contrast(),
        }
    }

    /// The light theme with text at 7:1 or more (WCAG AAA) on the panels and every row, and borders
    /// that stand out.
    fn light_high_contrast() -> Self {
        let ink = Color32::BLACK;
        Self {
            canvas: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            border: Color32::from_rgb(0x59, 0x59, 0x59),
            border_strong: ink,
            text: ink,
            text_secondary: Color32::from_rgb(0x26, 0x26, 0x26),
            text_tertiary: Color32::from_rgb(0x40, 0x40, 0x40),
            icon: ink,
            icon_secondary: Color32::from_rgb(0x26, 0x26, 0x26),
            hover: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            pressed: Color32::from_rgb(0xD0, 0xD0, 0xD0),
            field: Color32::from_rgb(0xF0, 0xF0, 0xF0),
            field_hover_border: ink,
            accent_text: Color32::from_rgb(0x00, 0x45, 0x2F),
            selected_row: Color32::from_rgb(0xC2, 0xF5, 0xE2),
            selected_row_child: Color32::from_rgb(0xDC, 0xFA, 0xEF),
            component: Color32::from_rgb(0x4B, 0x0F, 0xA3),
            component_row: Color32::from_rgb(0xE8, 0xDB, 0xFF),
            component_row_child: Color32::from_rgb(0xF2, 0xEA, 0xFF),
            danger: Color32::from_rgb(0x8A, 0x15, 0x00),
            tab_bar: Color32::from_rgb(0xD0, 0xD0, 0xD0),
            menu: ink,
            menu_dim: Color32::from_rgb(0xD0, 0xD0, 0xD0),
            focus: ink,
            ..Self::light()
        }
    }

    /// The dark theme likewise, on black.
    fn dark_high_contrast() -> Self {
        let ink = Color32::WHITE;
        Self {
            bg: Color32::BLACK,
            panel: Color32::BLACK,
            border: Color32::from_rgb(0xA6, 0xA6, 0xA6),
            border_strong: ink,
            text_secondary: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            text_tertiary: Color32::from_rgb(0xCC, 0xCC, 0xCC),
            icon: ink,
            icon_secondary: Color32::from_rgb(0xE6, 0xE6, 0xE6),
            hover: Color32::from_rgb(0x2E, 0x2E, 0x2E),
            pressed: Color32::from_rgb(0x3D, 0x3D, 0x3D),
            field: Color32::from_rgb(0x1F, 0x1F, 0x1F),
            field_hover_border: ink,
            accent_text: Color32::from_rgb(0x7D, 0xF5, 0xCB),
            selected_row: Color32::from_rgb(0x0A, 0x42, 0x32),
            selected_row_child: Color32::from_rgb(0x07, 0x30, 0x1F),
            component: Color32::from_rgb(0xE9, 0xB8, 0xFF),
            component_row: Color32::from_rgb(0x2F, 0x1A, 0x47),
            component_row_child: Color32::from_rgb(0x24, 0x13, 0x36),
            danger: Color32::from_rgb(0xFF, 0xA6, 0x92),
            tab_active: Color32::from_rgb(0x3D, 0x3D, 0x3D),
            menu: Color32::BLACK,
            menu_dim: Color32::from_rgb(0xD0, 0xD0, 0xD0),
            focus: ink,
            ..Self::dark()
        }
    }

    pub fn get(ctx: &Context) -> Tokens {
        ctx.data(|d| d.get_temp::<Tokens>(tokens_id())).unwrap_or_else(Tokens::light)
    }
}

/// Stable id for temporary theme tokens.
fn tokens_id() -> egui::Id {
    egui::Id::unique("lantern_fig_tokens")
}

/// egui's default for how long hover fades and openings animate.
const ANIMATION_TIME: f32 = 0.2;

/// Install tokens and egui visuals.
pub fn apply(ctx: &Context, t: Tokens) {
    apply_with(ctx, t, false);
}

/// [`apply`], with egui's own animations (hover fades, openings, smooth scrolling to a target) off
/// when the system or the preferences ask for reduced motion. Prototype transitions still play.
pub fn apply_with(ctx: &Context, t: Tokens, reduce_motion: bool) {
    ctx.data_mut(|d| d.insert_temp(tokens_id(), t));
    ctx.set_visuals(visuals(t));
    ctx.global_style_mut(|s| {
        s.spacing.item_spacing = egui::vec2(8.0, 6.0);
        s.spacing.button_padding = egui::vec2(8.0, 4.0);
        s.spacing.interact_size = egui::vec2(24.0, 24.0);
        s.spacing.menu_margin = egui::Margin::same(8);
        s.spacing.window_margin = egui::Margin::same(12);
        s.text_styles = [
            (TextStyle::Small, FontId::new(MIN_FONT_SIZE, FontFamily::Proportional)),
            (TextStyle::Body, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Button, FontId::new(11.0, FontFamily::Proportional)),
            (TextStyle::Heading, FontId::new(13.0, FontFamily::Name("semibold".into()))),
            (TextStyle::Monospace, FontId::new(11.0, FontFamily::Monospace)),
        ]
        .into();
        s.interaction.tooltip_delay = 0.4;
        s.animation_time = if reduce_motion { 0.0 } else { ANIMATION_TIME };
        s.scroll_animation = if reduce_motion { egui::style::ScrollAnimation::none() } else { egui::style::ScrollAnimation::default() };
        // Scroll bars: a handle in a tone of the text colour over the panel, never a bright
        // full-strength bar across the panels' controls. (egui's width: the window's resize edge
        // covers the outer 5 points of the bar.)
        s.spacing.scroll.active_handle_opacity = SCROLL_HANDLE_OPACITY;
        s.spacing.scroll.interact_handle_opacity = SCROLL_HANDLE_HOVER_OPACITY;
    });
}

/// How strongly a scroll bar's handle shows over its panel, and while hovered or dragged.
pub(crate) const SCROLL_HANDLE_OPACITY: f32 = 0.5;
pub(crate) const SCROLL_HANDLE_HOVER_OPACITY: f32 = 0.7;

/// egui visuals for tokens `t`.
fn visuals(t: Tokens) -> Visuals {
    let mut v = if t.dark { Visuals::dark() } else { Visuals::light() };
    v.panel_fill = t.panel;
    v.window_fill = t.panel;
    v.extreme_bg_color = t.field;
    v.faint_bg_color = t.hover;
    v.override_text_color = Some(t.text);
    v.window_stroke = Stroke::new(1.0, t.border);
    v.window_corner_radius = egui::CornerRadius::same(13);
    v.menu_corner_radius = egui::CornerRadius::same(13);
    v.selection.bg_fill = t.accent.gamma_multiply(0.3);
    // Also the colour of selected text on that highlight (and a focused text box's outline): the
    // theme's readable green, not the darker one that sinks into the dark theme's highlight.
    v.selection.stroke = Stroke::new(1.0, t.accent_text);
    v.hyperlink_color = t.accent_text;
    for w in [&mut v.widgets.inactive, &mut v.widgets.hovered, &mut v.widgets.active, &mut v.widgets.open, &mut v.widgets.noninteractive] {
        w.corner_radius = egui::CornerRadius::same(5);
        w.fg_stroke = Stroke::new(1.0, t.text);
    }
    v.widgets.noninteractive.bg_stroke = Stroke::new(1.0, t.border);
    v.widgets.noninteractive.bg_fill = t.panel;
    v.widgets.inactive.bg_fill = t.field;
    v.widgets.inactive.weak_bg_fill = Color32::TRANSPARENT;
    v.widgets.inactive.bg_stroke = Stroke::NONE;
    v.widgets.hovered.bg_fill = t.hover;
    v.widgets.hovered.weak_bg_fill = t.hover;
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, t.field_hover_border);
    v.widgets.active.bg_fill = t.pressed;
    v.widgets.active.weak_bg_fill = t.pressed;
    v.widgets.active.bg_stroke = Stroke::new(1.0, ACCENT);
    v.popup_shadow = egui::Shadow { offset: [0, 4], blur: 16, spread: 0, color: t.shadow };
    v.window_shadow = egui::Shadow { offset: [0, 8], blur: 24, spread: 0, color: t.shadow };
    v.text_cursor.stroke = Stroke::new(1.0, ACCENT);
    v
}

/// Draw `f` with the dark tokens and visuals: controls on the dark popovers (the style browser's
/// style editor), whichever theme the app shows.
pub fn on_dark<R>(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let ctx = ui.ctx().clone();
    let saved = Tokens::get(&ctx);
    let dark = Tokens::dark();
    ctx.data_mut(|d| d.insert_temp(tokens_id(), dark));
    let r = ui
        .scope(|ui| {
            *ui.visuals_mut() = visuals(dark);
            f(ui)
        })
        .inner;
    ctx.data_mut(|d| d.insert_temp(tokens_id(), saved));
    r
}

/// UI fonts: Inter and the Archivo wordmark (from the lantern-fonts build input) when present;
/// otherwise egui's defaults. With
/// `system`, also system faces for scripts those lack (Hebrew, joined Arabic, Ethiopic, the Indic
/// scripts and the others [`crate::bidi::script_fallbacks`] names) so names in them show,
/// and faces for the CJK scripts in `cjk` ([`crate::cjk`]), and the colour emoji face with its
/// [`crate::cjk::EMOJI`] bit, ahead of egui's monochrome emoji.
///
/// The lantern-fonts set embeds Noto Sans Arabic and Noto Sans Hebrew; with `system` off those
/// built-in faces are the whole RTL fallback, so tests and releases do not depend on installed fonts.
pub fn install_fonts(ctx: &Context, system: bool, cjk: u8) {
    load_fonts(ctx, font_definitions(system, cjk));
}

/// Lay the interface out with `fonts`.
fn load_fonts(ctx: &Context, fonts: FontDefinitions) {
    // Through the runtime's font loader: it records what framework text reads of the definitions
    // (the semibold family Lantern Fig defines), and a pass that installs them is laid out again.
    lantern_ui::fonts::load(ctx, fonts);
    crate::layers::invalidate_font_widths(ctx);
}

/// The system faces being read for the interface away from its thread (a CJK face is 10–20 MB):
/// the interface keeps its fonts until they arrive.
pub(crate) struct FontJob(std::sync::mpsc::Receiver<FontDefinitions>);

impl FontJob {
    /// Read the faces [`install_fonts`] would with `cjk`; `None` when no worker can start.
    pub(crate) fn start(ctx: &Context, cjk: u8) -> Option<Self> {
        let (tx, rx) = std::sync::mpsc::channel();
        let repaint = ctx.clone();
        let read = move || {
            let _ = tx.send(font_definitions(true, cjk));
            repaint.request_repaint_of(egui::ViewportId::ROOT);
        };
        std::thread::Builder::new().name("lantern-fig-ui-fonts".into()).spawn(read).ok()?;
        Some(Self(rx))
    }

    /// Install the faces once they are read. Whether the job is over (it failed, too: the
    /// interface keeps the fonts it has).
    pub(crate) fn install(&self, ctx: &Context) -> bool {
        match self.0.try_recv() {
            Ok(fonts) => load_fonts(ctx, fonts),
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => log::warn!("the interface's system fonts couldn't be read"),
        }
        true
    }
}

/// The fonts [`install_fonts`] installs.
fn font_definitions(system: bool, cjk: u8) -> FontDefinitions {
    let mut fonts = FontDefinitions::default();
    let find = |family: &str, style: &str| lantern_fig_text::LANTERN_FONTS.iter().find(|f| f.family == family && f.style == style).map(|f| f.bytes);
    let regular = find("Inter", "Regular");
    let semibold = find("Inter", "SemiBold").or_else(|| find("Inter", "Bold"));
    if let Some(r) = regular {
        fonts.font_data.insert("inter".into(), Arc::new(FontData::from_static(r)));
        if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
            list.insert(0, "inter".into());
        }
    }
    let sb_name = if let Some(sb) = semibold {
        fonts.font_data.insert("inter-semibold".into(), Arc::new(FontData::from_static(sb)));
        "inter-semibold"
    } else {
        "inter"
    };
    let mut semi: Vec<String> = Vec::new();
    if fonts.font_data.contains_key(sb_name) {
        semi.push(sb_name.into());
    }
    semi.extend(fonts.families.get(&FontFamily::Proportional).cloned().unwrap_or_default());
    fonts.families.insert(FontFamily::Name("semibold".into()), semi);
    // Keep the logo's typeface independent of UI text. System Archivo is used when available;
    // releases with lantern-fonts embed it so the wordmark does not depend on installation.
    let archivo = find("Archivo", "SemiBold").map(FontData::from_static).or_else(|| {
        system.then(|| lantern_fig_text::find_face("Archivo", "SemiBold")).flatten().filter(|face| face.family == "Archivo").map(|face| font_data(&face))
    });
    let mut brand = Vec::new();
    if let Some(data) = archivo {
        fonts.font_data.insert("archivo".into(), Arc::new(data));
        brand.push("archivo".into());
    }
    brand.extend(fonts.families.get(&FontFamily::Name("semibold".into())).cloned().unwrap_or_default());
    fonts.families.insert(FontFamily::Name("brand".into()), brand);
    // CJK and other scripts from lantern-fonts as fallbacks (Noto Sans CJK only with LANTERN_FIG_EMBED_CJK).
    const BUILT_IN: [&str; 7] =
        ["Inter", "BIZ UDPGothic", "Noto Sans CJK SC", "Noto Sans Arabic", "Noto Sans Hebrew", "Noto Sans Georgian", "Noto Sans Thai"];
    let lang = crate::i18n::current().map_or("en", |l| l.code);
    // A Chinese UI draws Han in a Chinese face: the built-in Japanese one goes after the system faces.
    let late = |family: &str| family == "BIZ UDPGothic" && crate::cjk::language(lang) == crate::cjk::HAN;
    let lantern = |last: bool| {
        lantern_fig_text::LANTERN_FONTS
            .iter()
            .filter(move |f| f.family != "Inter" && f.style == "Regular" && BUILT_IN.contains(&f.family) && late(f.family) == last)
            .map(|f| (format!("lantern-{}", f.family), crate::cjk::ui_font(f.family, FontData::from_static(f.bytes))))
    };
    let mut extra: Vec<(String, FontData)> = lantern(false).collect();
    if system {
        // What the built-in faces above already draw.
        let embedded = |c: char| {
            BUILT_IN
                .into_iter()
                .filter(|f| !late(f) && lantern_fig_text::LANTERN_FONTS.iter().any(|cf| cf.family == *f))
                .filter_map(|f| lantern_fig_text::find_face(f, "Regular"))
                .any(|x| x.has_char(c))
        };
        let mut taken = Vec::new();
        extra.extend(crate::bidi::script_fallbacks(&embedded, &mut taken));
        extra.extend(key_symbol_fallbacks(&embedded, &mut taken));
        extra.extend(crate::cjk::faces(cjk, lang, &embedded).iter().map(|f| {
            let (key, data) = system_font(f);
            (key, crate::cjk::ui_font(&f.family, data))
        }));
    }
    extra.extend(lantern(true));
    let emoji = (system && cjk & crate::cjk::EMOJI != 0).then(color_emoji).flatten();
    let emoji_key = emoji.as_ref().map(|(key, _)| key.clone());
    for (key, data) in emoji.into_iter().chain(extra) {
        fonts.font_data.insert(key.clone(), Arc::new(data));
        for fam in [FontFamily::Proportional, FontFamily::Name("semibold".into())] {
            if let Some(list) = fonts.families.get_mut(&fam) {
                // Colour emoji ahead of egui's monochrome ones; the other faces after everything.
                let at = emoji_key.as_ref().filter(|k| **k == key).and_then(|_| list.iter().position(|n| n == "NotoEmoji-Regular"));
                list.insert(at.unwrap_or(list.len()), key.clone());
            }
        }
    }
    fonts
}

/// The system's colour emoji face. Desktop only: the web build draws no colour glyphs, and Noto
/// Color Emoji has no outlines to fall back on.
fn color_emoji() -> Option<(String, FontData)> {
    if cfg!(target_arch = "wasm32") {
        return None;
    }
    lantern_fig_text::face_with_char('\u{1F600}', &lantern_fig_text::EMOJI_FAMILIES).map(|f| system_font(&f))
}

/// A system face's egui font name and data.
fn system_font(face: &lantern_fig_text::Face) -> (String, FontData) {
    (format!("system-{}-{}", face.family, face.style), font_data(face))
}

/// The glyphs macOS shortcuts are written with ([`lantern_fig_engine::keymap::display`]).
const KEY_SYMBOLS: &str = "⌃⌥⇧⌘⌫↵⇥⇞⇟←→↑↓";
/// System families that have them, in order of preference.
const KEY_FAMILIES: [&str; 6] = ["Lucida Grande", "Apple Symbols", "Segoe UI Symbol", "DejaVu Sans", "Noto Sans Symbols 2", "FreeSans"];

/// System faces for the shortcut glyphs the UI's own fonts lack (egui's default face has ⌘ but
/// not ⌥ or ↵); `taken` as for [`system_fallbacks`].
fn key_symbol_fallbacks(have: &dyn Fn(char) -> bool, taken: &mut Vec<Arc<lantern_fig_text::Face>>) -> Vec<(String, FontData)> {
    system_fallbacks(KEY_SYMBOLS.chars(), &KEY_FAMILIES, have, taken)
}

/// System faces, the first of `families` that has each, for the `samples` neither the UI's own
/// fonts (`have`) nor the faces already `taken` draw. Each face found joins `taken`, so a face that
/// several lists name is added once.
pub(crate) fn system_fallbacks(
    samples: impl IntoIterator<Item = char>,
    families: &[&str],
    have: &dyn Fn(char) -> bool,
    taken: &mut Vec<Arc<lantern_fig_text::Face>>,
) -> Vec<(String, FontData)> {
    let mut out = Vec::new();
    for c in samples {
        if have(c) || taken.iter().any(|f| f.has_char(c)) {
            continue;
        }
        let Some(face) = lantern_fig_text::face_with_char(c, families) else { continue };
        out.push(system_font(&face));
        taken.push(face);
    }
    out
}

/// egui font data over a face's bytes, without copying them (CJK faces are 10–20 MB). Font
/// database faces are never dropped, so a system face's shared bytes are kept for good: leaking
/// one more reference to them costs a pointer and gives egui the `'static` slice it needs.
pub fn font_data(face: &lantern_fig_text::Face) -> FontData {
    let bytes: &'static [u8] = match &face.bytes {
        lantern_fig_text::fontdb::FontBytes::Static(b) => b,
        lantern_fig_text::fontdb::FontBytes::Shared(v) => shared_font_bytes(v),
    };
    let mut data = FontData::from_static(bytes);
    data.index = face.index;
    data
}

/// The `'static` view of a system face's shared bytes, kept per face: installing the fonts again
/// (a new script shows, the language changes) takes the same slice instead of leaking one more
/// reference each time.
fn shared_font_bytes(bytes: &Arc<Vec<u8>>) -> &'static [u8] {
    static KEPT: std::sync::Mutex<Vec<(usize, &'static [u8])>> = std::sync::Mutex::new(Vec::new());
    let key = Arc::as_ptr(bytes) as usize;
    let mut kept = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((_, kept)) = kept.iter().find(|(k, _)| *k == key) {
        return kept;
    }
    let leaked: &'static [u8] = Box::leak(Box::new(bytes.clone())).as_slice();
    kept.push((key, leaked));
    leaked
}

/// The smallest text the interface draws, in points: `regular`, `semibold` and the text styles raise
/// anything smaller to it.
pub const MIN_FONT_SIZE: f32 = 11.0;

pub fn semibold(size: f32) -> FontId {
    FontId::new(size.max(MIN_FONT_SIZE), FontFamily::Name("semibold".into()))
}

pub fn brand(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("brand".into()))
}

/// The two-tone Archivo wordmark used in the home sidebar and About window.
pub fn paint_wordmark(painter: &egui::Painter, left_center: egui::Pos2, size: f32, t: &Tokens) {
    let font = brand(size);
    let lantern = painter.layout_no_wrap("Lantern ".into(), font.clone(), t.text);
    let lantern_width = lantern.size().x;
    painter.galley(egui::pos2(left_center.x, left_center.y - lantern.size().y / 2.0), lantern, t.text);
    painter.text(egui::pos2(left_center.x + lantern_width, left_center.y), egui::Align2::LEFT_CENTER, "Fig", font, t.accent_text);
}

/// Paint the Lantern Fig app icon from the existing app asset.
pub fn paint_app_icon(ui: &egui::Ui, rect: egui::Rect) {
    static ICON: OnceLock<Option<egui::ColorImage>> = OnceLock::new();
    let image = ICON.get_or_init(|| {
        let rgba = image::load_from_memory(include_bytes!("../../../assets/app-icon/lantern-fig-64.png")).ok()?.to_rgba8();
        Some(egui::ColorImage::from_rgba_unmultiplied([rgba.width() as usize, rgba.height() as usize], rgba.as_raw()))
    });
    let Some(image) = image else {
        ui.painter().rect_filled(rect, egui::CornerRadius::same(5), BRAND);
        crate::icons::paint(ui.painter(), rect.shrink(rect.width() * 0.22), crate::icons::Icon::Logo, ACCENT_ON);
        return;
    };
    let id = egui::Id::unique("lantern_fig_original_app_icon");
    let texture = ui.ctx().data(|data| data.get_temp::<egui::TextureHandle>(id)).unwrap_or_else(|| {
        let texture = ui.ctx().load_texture("lantern-fig-original-app-icon", image.clone(), egui::TextureOptions::LINEAR);
        ui.ctx().data_mut(|data| data.insert_temp(id, texture.clone()));
        texture
    });
    ui.painter().image(texture.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
}

pub fn regular(size: f32) -> FontId {
    FontId::new(size.max(MIN_FONT_SIZE), FontFamily::Proportional)
}

pub fn c32(c: lantern_fig_color::Color) -> Color32 {
    let [r, g, b, a] = c.to_rgba8();
    Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// Stable id for the current document-to-screen colour conversion.
fn screen_conversion_id() -> egui::Id {
    egui::Id::unique("lantern_fig_screen_conversion")
}

/// Remember the colour profile of the document on screen (once per frame): document colours drawn
/// by the UI ([`doc_c32`]) go from it to the screen's sRGB.
pub fn set_doc_profile(ctx: &Context, profile: lantern_fig_color::ColorProfile) {
    let conv = profile.conversion_to(lantern_fig_color::ColorProfile::Srgb);
    ctx.data_mut(|d| d.insert_temp(screen_conversion_id(), conv));
}

/// A document colour (a paint, swatch, background) for the screen: converted from the document's
/// colour profile to sRGB. UI chrome colours use [`c32`].
pub fn doc_c32(ctx: &Context, c: lantern_fig_color::Color) -> Color32 {
    let conv = ctx.data(|d| d.get_temp::<lantern_fig_color::ProfileConversion>(screen_conversion_id()));
    c32(conv.map_or(c, |k| k.apply(c)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn no_font_is_drawn_below_the_minimum() {
        for size in [8.0, 9.0, 10.0, 10.5] {
            assert!(super::regular(size).size >= super::MIN_FONT_SIZE);
            assert!(super::semibold(size).size >= super::MIN_FONT_SIZE);
        }
        assert_eq!(super::regular(13.0).size, 13.0);
    }

    use super::*;

    #[test]
    fn high_contrast_text_reaches_seven_to_one_on_every_row_and_borders_show() {
        for dark in [false, true] {
            let t = Tokens::of(dark, true);
            assert_eq!(t.dark, dark);
            let rows = [t.panel, t.bg, t.field, t.hover, t.selected_row, t.selected_row_child, t.component_row, t.component_row_child];
            for (what, ink) in [("text", t.text), ("secondary", t.text_secondary), ("dim", t.text_tertiary), ("accent", t.accent_text)] {
                for bg in rows {
                    let ratio = c(ink).contrast(c(bg));
                    assert!(ratio >= 7.0, "dark {dark}: {what} on {bg:?} is {ratio:.2}:1");
                }
            }
            for (what, ink) in [("component", t.component), ("danger", t.danger), ("icon", t.icon_secondary)] {
                assert!(c(ink).contrast(c(t.panel)) >= 7.0, "dark {dark}: {what} on the panel");
            }
            for (what, line) in [("border", t.border), ("strong border", t.border_strong), ("focus ring", t.focus)] {
                assert!(c(line).contrast(c(t.panel)) >= 4.5, "dark {dark}: {what} on the panel");
            }
            assert_ne!(t, Tokens::of(dark, false));
        }
    }

    #[test]
    fn system_faces_are_read_on_a_worker_and_installed_when_they_arrive() {
        let ctx = Context::default();
        let job = FontJob::start(&ctx, 0).expect("a worker");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !job.install(&ctx) {
            assert!(std::time::Instant::now() < deadline, "the faces were read");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let brand = ui.painter().layout_no_wrap("Lantern Fig".into(), brand(20.0), Color32::WHITE);
            assert!(brand.size().x > 0.0, "the interface's own families are defined with them");
        });
        out.textures_delta.clear();
    }

    #[test]
    fn canvas_overlays_take_the_green_that_stands_out_on_the_page() {
        let ctx = Context::default();
        assert_eq!(canvas_accent(&ctx), ACCENT, "before any page shows");
        set_canvas_page(&ctx, Color32::from_rgb(0x1E, 0x1E, 0x1E));
        assert_eq!(canvas_accent(&ctx), BRAND, "the bright green on a dark page");
        set_canvas_page(&ctx, Color32::WHITE);
        assert_eq!(canvas_accent(&ctx), ACCENT, "the darker green on a light page");
        set_canvas_page(&ctx, Color32::from_rgb(0xF5, 0xF5, 0xF5));
        assert_eq!(canvas_accent(&ctx), ACCENT);
        // White text never sits on the bright green.
        assert_eq!(under_white(BRAND), ACCENT);
        assert_eq!(under_white(COMPONENT), COMPONENT);
    }

    /// `fill` (premultiplied, maybe translucent) painted over the opaque `bg`.
    fn over(fill: Color32, bg: Color32) -> Color32 {
        let k = 1.0 - f32::from(fill.a()) / 255.0;
        let mix = |f: u8, b: u8| (f32::from(f) + f32::from(b) * k).round().min(255.0) as u8;
        Color32::from_rgb(mix(fill.r(), bg.r()), mix(fill.g(), bg.g()), mix(fill.b(), bg.b()))
    }

    #[test]
    fn disabled_and_selected_text_stay_readable_in_both_themes() {
        for t in [Tokens::light(), Tokens::dark()] {
            let theme = if t.dark { "dark" } else { "light" };
            // Disabled text (a disabled button's label, placeholders) on panels, fields and
            // selected rows, still dimmer than secondary text.
            for bg in [t.panel, t.field, t.hover, t.selected_row, t.selected_row_child, t.component_row, t.component_row_child] {
                let ratio = c(t.text_tertiary).contrast(c(bg));
                assert!(ratio >= 4.5, "{theme}: dim text {:?} on {bg:?} is {ratio:.2}:1", t.text_tertiary);
                assert!(ratio < c(t.text_secondary).contrast(c(bg)), "{theme}: dim text reads dimmer than secondary text");
            }
            // Selected text (renaming a page or layer, any text box) on the selection highlight.
            let v = visuals(t);
            for bg in [t.panel, t.field] {
                let highlight = over(v.selection.bg_fill, bg);
                let ratio = c(v.selection.stroke.color).contrast(c(highlight));
                assert!(ratio >= 3.0, "{theme}: selected text on {highlight:?} is {ratio:.2}:1");
            }
        }
    }

    #[test]
    fn ui_font_draws_every_mac_shortcut_glyph() {
        lantern_fig_text::scan_system_fonts();
        let lacking: String = KEY_SYMBOLS.chars().filter(|c| lantern_fig_text::face_with_char(*c, &KEY_FAMILIES).is_none()).collect();
        if !lacking.is_empty() {
            eprintln!("no system face here draws {lacking}; skipping");
            return;
        }
        let ctx = Context::default();
        install_fonts(&ctx, true, 0);
        let input =
            egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 100.0))), ..Default::default() };
        ctx.run_ui(input, |_| {}).textures_delta.clear();
        ctx.fonts_mut(|f| {
            for c in KEY_SYMBOLS.chars() {
                for font in [regular(11.0), semibold(11.0)] {
                    assert!(f.has_glyphs(&font, &c.to_string()), "UI font draws {c:?}");
                }
            }
        });
    }

    #[test]
    fn ui_font_draws_thai_with_the_built_in_thai_face() {
        // The web build has no system fonts: Thai layer names, frame labels and field text are drawn
        // by lantern-fonts' Noto Sans Thai, a built-in fallback, when the build embeds it.
        if !lantern_fig_text::LANTERN_FONTS.iter().any(|f| f.family == "Noto Sans Thai") {
            eprintln!("built without lantern-fonts' Noto Sans Thai; skipping");
            return;
        }
        let ctx = Context::default();
        install_fonts(&ctx, false, 0);
        let input =
            egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::pos2(0.0, 0.0), egui::vec2(100.0, 100.0))), ..Default::default() };
        ctx.run_ui(input, |_| {}).textures_delta.clear();
        // "ภาษาไทย" (the Thai language) and "น้ำ" (water: a tone mark over SARA AM).
        let thai = "\u{0E20}\u{0E32}\u{0E29}\u{0E32}\u{0E44}\u{0E17}\u{0E22} \u{0E19}\u{0E49}\u{0E33}";
        ctx.fonts_mut(|f| {
            for font in [regular(11.0), semibold(11.0)] {
                assert!(f.has_glyphs(&font, thai), "UI font draws {thai:?}");
            }
        });
    }
}

#[cfg(test)]
mod font_bytes_tests {
    use super::*;

    #[test]
    fn installing_a_face_again_reuses_its_bytes() {
        let face = Arc::new(vec![1u8, 2, 3, 4]);
        let first = shared_font_bytes(&face);
        let second = shared_font_bytes(&face.clone());
        assert_eq!(first.as_ptr(), second.as_ptr(), "the same slice, not another leaked reference");
        assert_eq!(first, &[1, 2, 3, 4]);
        let other = Arc::new(vec![9u8]);
        assert_eq!(shared_font_bytes(&other), &[9]);
    }
}
