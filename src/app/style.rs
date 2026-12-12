//! Colours and theme.

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Stroke, pos2, vec2};

pub const ACCENT: Color32 = Color32::from_rgb(99, 102, 241);
pub const DANGER: Color32 = Color32::from_rgb(225, 72, 72);
pub const SUCCESS: Color32 = Color32::from_rgb(34, 160, 107);

/// Texture coordinates of a whole image.
pub fn unit_uv() -> Rect {
    Rect::from_min_max(Pos2::ZERO, pos2(1.0, 1.0))
}

pub fn apply_style(ctx: &egui::Context, dark: bool) {
    let theme = if dark { egui::Theme::Dark } else { egui::Theme::Light };
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    v.selection.bg_fill = ACCENT.gamma_multiply(if dark { 0.7 } else { 0.85 });
    v.selection.stroke = Stroke::new(1.0, Color32::WHITE);
    v.hyperlink_color = ACCENT;
    v.window_corner_radius = CornerRadius::same(12);
    v.menu_corner_radius = CornerRadius::same(8);
    for w in [
        &mut v.widgets.noninteractive,
        &mut v.widgets.inactive,
        &mut v.widgets.hovered,
        &mut v.widgets.active,
        &mut v.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(6);
    }
    v.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT);
    v.widgets.active.bg_fill = ACCENT;
    if !dark {
        v.panel_fill = Color32::from_rgb(250, 250, 252);
        v.faint_bg_color = Color32::from_rgb(241, 242, 247);
    }
    ctx.set_visuals_of(theme, v);
    ctx.set_theme(theme);
    ctx.all_styles_mut(|s| {
        s.spacing.button_padding = vec2(9.0, 4.0);
        s.spacing.item_spacing = vec2(7.0, 6.0);
    });
}
