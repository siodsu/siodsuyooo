//! Shared UI theme for the desktop (egui/eframe) front-end.
//!
//! This module is the single design source for `app-linux` (the `ui-client`
//! binary) which is also what `app-windows` launches, so Windows and Linux
//! share the exact same look. It provides:
//!   * the obisidian→emerald-graphite palette and glassmorphism primitives
//!     (`glass_card`, `glass_button`, `accent_button`),
//!   * iOS-style animated toggles and a segmented tab bar,
//!   * hand-drawn vector icons (no font glyphs), and
//!   * smooth 60 FPS animation helpers built on `ctx.animate_*` + repaint.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, CursorIcon, FontId, Painter, Pos2, Rect, Response, Sense,
    Stroke, StrokeKind, Ui, Vec2, pos2, vec2,
};

// ---------------------------------------------------------------------------
// Palette
// ---------------------------------------------------------------------------

/// Deep obsidian-black at the top of the vertical background gradient.
pub const BG_TOP: Color32 = Color32::from_rgb(0x0A, 0x0D, 0x12);
/// Dark emerald-graphite at the bottom of the vertical background gradient.
pub const BG_BOTTOM: Color32 = Color32::from_rgb(0x11, 0x19, 0x21);

/// Emerald-teal accent (active status, progress bar, toggles).
pub const ACCENT: Color32 = Color32::from_rgb(0x10, 0xB9, 0x81);
/// Lighter emerald-teal accent for hovers and gradients.
pub const ACCENT_SOFT: Color32 = Color32::from_rgb(0x34, 0xD3, 0x99);

/// Semi-transparent emerald-graphite glass fill `rgba(24, 34, 42, 185)`.
pub const GLASS_FILL: Color32 = Color32::from_rgba_unmultiplied_const(24, 34, 42, 185);
/// Slightly brighter glass fill for hover/pressed states.
pub const GLASS_FILL_HOVER: Color32 = Color32::from_rgba_unmultiplied_const(36, 50, 60, 200);
/// 1px light sheen along the top edge of glass surfaces `rgba(255,255,255,28)`.
pub const GLASS_HILIGHT: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 28);
/// Soft outline for glass surfaces.
pub const GLASS_BORDER: Color32 = Color32::from_rgba_unmultiplied_const(255, 255, 255, 22);

/// Primary text on dark surfaces.
pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xE9, 0xF0, 0xF6);
/// Muted / secondary text.
pub const TEXT_MUTED: Color32 = Color32::from_rgb(0x8A, 0x9A, 0xAA);
/// Disconnected / error accent.
pub const DANGER: Color32 = Color32::from_rgb(0xEF, 0x44, 0x44);

/// Uniform corner radius used by glass surfaces.
pub fn radius(v: u8) -> CornerRadius {
    CornerRadius::same(v)
}

/// Linear interpolation in `0..=1`.
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Linear blend between two colors (alpha preserved).
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    let t = t.clamp(0.0, 1.0);
    let lerp_u8 = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgba_premultiplied(
        lerp_u8(a.r(), b.r()),
        lerp_u8(a.g(), b.g()),
        lerp_u8(a.b(), b.b()),
        lerp_u8(a.a(), b.a()),
    )
}

/// Switches the cursor to a pointing hand while hovering `response`.
pub fn hand_on_hover(ui: &Ui, response: &Response) {
    if response.hovered() || response.is_pointer_button_down_on() {
        ui.output_mut(|output| output.cursor_icon = CursorIcon::PointingHand);
    }
}

// ---------------------------------------------------------------------------
// Background
// ---------------------------------------------------------------------------

/// Paints a vertical gradient across `rect` (approximated with thin bands).
pub fn paint_vertical_gradient(painter: &Painter, rect: Rect, top: Color32, bottom: Color32) {
    let steps = 48;
    for i in 0..steps {
        let t0 = i as f32 / steps as f32;
        let t1 = (i + 1) as f32 / steps as f32;
        let color = mix(top, bottom, (t0 + t1) * 0.5);
        let band = Rect::from_min_max(
            pos2(rect.left(), rect.top() + rect.height() * t0),
            pos2(rect.right(), rect.top() + rect.height() * t1),
        );
        painter.rect_filled(band, 0.0, color);
    }
}

// ---------------------------------------------------------------------------
// Glass primitives
// ---------------------------------------------------------------------------

/// A glassmorphism card: translucent emerald-graphite fill, a 1px top light
/// sheen and a soft outline.
pub fn glass_card<R>(ui: &mut Ui, add_contents: impl FnOnce(&mut Ui) -> R) -> egui::InnerResponse<R> {
    let frame = egui::Frame::new()
        .fill(GLASS_FILL)
        .stroke(Stroke::new(1.0, GLASS_BORDER))
        .corner_radius(radius(16))
        .inner_margin(egui::Margin::symmetric(16, 14));
    let inner = frame.show(ui, add_contents);
    let rect = inner.response.rect;
    // 1px light sheen along the top edge (drawn after so it sits on the border).
    let hl = rect.shrink(1.5);
    ui.painter().line_segment(
        [hl.left_top(), hl.right_top()],
        Stroke::new(1.0, GLASS_HILIGHT),
    );
    inner
}

/// A translucent glass button with a top sheen and soft outline.
pub fn glass_button(ui: &mut Ui, text: impl ToString, min_size: Vec2) -> Response {
    let text = text.to_string();
    let desired = vec2(min_size.x.max(60.0), min_size.y.max(38.0));
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    hand_on_hover(ui, &response);
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = response.is_pointer_button_down_on();
        let draw = if pressed { rect.shrink(1.5) } else { rect };
        let mut fill = mix(GLASS_FILL, GLASS_FILL_HOVER, hover);
        if pressed {
            fill = mix(fill, Color32::from_black_alpha(120), 0.35);
        }
        let border = mix(GLASS_BORDER, ACCENT, 0.5 * hover);
        let painter = ui.painter();
        painter.rect_filled(draw, radius(12), fill);
        painter.rect_stroke(draw, radius(12), Stroke::new(1.0, border), StrokeKind::Inside);
        painter.line_segment(
            [draw.left_top() + vec2(1.0, 0.0), draw.right_top() + vec2(-1.0, 0.0)],
            Stroke::new(1.0, GLASS_HILIGHT),
        );
        let text_color = if pressed { TEXT_PRIMARY.gamma_multiply(0.85) } else { TEXT_PRIMARY };
        painter.text(
            draw.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(15.0),
            text_color,
        );
    }
    response
}

/// An emerald-tinted glass button used for primary actions.
pub fn accent_button(ui: &mut Ui, text: impl ToString, min_size: Vec2) -> Response {
    let text = text.to_string();
    let desired = vec2(min_size.x.max(60.0), min_size.y.max(38.0));
    let (rect, response) = ui.allocate_exact_size(desired, Sense::click());
    hand_on_hover(ui, &response);
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = response.is_pointer_button_down_on();
        let draw = if pressed { rect.shrink(1.5) } else { rect };
        let mut fill = mix(ACCENT, ACCENT_SOFT, hover);
        if pressed {
            fill = mix(fill, Color32::from_black_alpha(120), 0.25);
        }
        let painter = ui.painter();
        painter.rect_filled(draw, radius(12), fill);
        painter.line_segment(
            [draw.left_top() + vec2(2.0, 0.0), draw.right_top() + vec2(-2.0, 0.0)],
            Stroke::new(1.0, GLASS_HILIGHT),
        );
        let text_color = if pressed {
            Color32::from_rgb(0x05, 0x20, 0x16).gamma_multiply(0.85)
        } else {
            Color32::from_rgb(0x05, 0x20, 0x16)
        };
        painter.text(
            draw.center(),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(15.0),
            text_color,
        );
    }
    response
}

/// A round glass icon button that draws a vector icon via `icon`.
pub fn icon_button(
    ui: &mut Ui,
    size: f32,
    icon: fn(&Painter, Pos2, f32, Color32),
    color: Color32,
) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(size, size), Sense::click());
    hand_on_hover(ui, &response);
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = response.is_pointer_button_down_on();
        let center = rect.center();
        let draw_r = (size * 0.5) * if pressed { 0.94 } else { 1.0 };
        let fill = mix(GLASS_FILL, GLASS_FILL_HOVER, hover);
        let border = mix(GLASS_BORDER, ACCENT, 0.5 * hover);
        let painter = ui.painter();
        painter.circle_filled(center, draw_r, fill);
        painter.circle_stroke(center, draw_r, Stroke::new(1.0, border));
        painter.line_segment(
            [rect.left_top() + vec2(4.0, 1.0), rect.right_top() + vec2(-4.0, 1.0)],
            Stroke::new(1.0, GLASS_HILIGHT),
        );
        icon(painter, center, size * 0.26, color);
    }
    response
}

/// A 24x24 glass close button (vector `×`) used by floating banners.
pub fn close_button(ui: &mut Ui, opacity: f32) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::click());
    hand_on_hover(ui, &response);
    if ui.is_rect_visible(rect) {
        let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
        let pressed = response.is_pointer_button_down_on();
        let highlight = if pressed { 1.0 } else { hover };
        let painter = ui.painter();
        let center = rect.center();
        if highlight > 0.001 {
            let bg = Color32::from_rgba_unmultiplied(255, 255, 255, (40.0 * highlight) as u8);
            painter.circle_filled(center, 11.0, bg.gamma_multiply(opacity));
        }
        let color = TEXT_PRIMARY.gamma_multiply(opacity);
        painter.line_segment(
            [pos2(center.x - 4.5, center.y - 4.5), pos2(center.x + 4.5, center.y + 4.5)],
            Stroke::new(1.6, color),
        );
        painter.line_segment(
            [pos2(center.x - 4.5, center.y + 4.5), pos2(center.x + 4.5, center.y - 4.5)],
            Stroke::new(1.6, color),
        );
    }
    response
}

/// An animated iOS-style toggle switch. The thumb slides smoothly and the track
/// fades from graphite to emerald.
pub fn ios_toggle(ui: &mut Ui, on: &mut bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(46.0, 26.0), Sense::click());
    hand_on_hover(ui, &response);
    if response.clicked() {
        *on = !*on;
    }
    let t = ui.ctx().animate_bool(response.id.with("toggle"), *on);
    let hover = ui.ctx().animate_bool(response.id.with("hover"), response.hovered());
    let pressed = response.is_pointer_button_down_on();
    if ui.is_rect_visible(rect) {
        let draw = if pressed { rect.shrink(1.0) } else { rect };
        let track_base = mix(Color32::from_rgb(0x2A, 0x35, 0x3F), Color32::from_rgb(0x38, 0x46, 0x52), hover);
        let track = mix(track_base, ACCENT, t);
        let border = mix(GLASS_BORDER, ACCENT, hover * 0.6);
        let painter = ui.painter();
        painter.rect_filled(draw, radius(13), track);
        painter.rect_stroke(draw, radius(13), Stroke::new(1.0, border), StrokeKind::Inside);
        let r = draw.height() * 0.5 - 3.0;
        let x = lerp(draw.left() + r + 2.0, draw.right() - r - 2.0, t);
        painter.circle_filled(pos2(x, draw.center().y), r, Color32::WHITE);
    }
    response
}

/// A glass toggle row: an iOS switch on the right, a label on the left.
pub fn toggle_row(ui: &mut Ui, label: &str, on: &mut bool) {
    ui.horizontal(|ui| {
        ui.add_space(2.0);
        ui.label(egui::RichText::new(label).size(14.0).color(TEXT_PRIMARY));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let changed = ios_toggle(ui, on).clicked();
            // The toggle already flips internally; `changed` kept for clarity.
            let _ = changed;
        });
    });
}

/// A single-row segmented control with a smoothly sliding emerald indicator.
pub fn segmented_tabs(ui: &mut Ui, salt: &str, selected: &mut usize, items: &[&str]) {
    let n = items.len().max(1);
    let width = ui.available_width();
    let seg_w = width / n as f32;
    let height = 40.0;
    let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let mut responses = Vec::with_capacity(n);
    for i in 0..n {
        let seg = Rect::from_min_size(
            pos2(rect.left() + i as f32 * seg_w, rect.top()),
            vec2(seg_w, height),
        );
        responses.push(ui.interact(
            seg,
            ui.scope_id().with(("segmented-item", salt, i)),
            Sense::click(),
        ));
    }
    for (i, response) in responses.iter().enumerate() {
        hand_on_hover(ui, response);
        if response.clicked() {
            *selected = i;
        }
    }
    let active_t = ui.ctx().animate_value_with_time(
        ui.scope_id().with(("segmented", salt)),
        *selected as f32,
        0.18,
    );

    let mut hovers = Vec::with_capacity(n);
    for response in &responses {
        hovers.push((
            ui.ctx().animate_bool(response.id.with("hover"), response.hovered()),
            response.is_pointer_button_down_on(),
        ));
    }
    let painter = ui.painter();

    // Track.
    painter.rect_filled(rect, radius(12), GLASS_FILL);
    painter.rect_stroke(rect, radius(12), Stroke::new(1.0, GLASS_BORDER), StrokeKind::Inside);

    // Hover fill for inactive segments.
    for (i, (hover, pressed)) in hovers.iter().enumerate() {
        if i == *selected || (*hover <= 0.001 && !pressed) {
            continue;
        }
        let seg = Rect::from_min_size(
            pos2(rect.left() + i as f32 * seg_w + 4.0, rect.top() + 4.0),
            vec2(seg_w - 8.0, height - 8.0),
        );
        let fill = GLASS_FILL_HOVER.gamma_multiply(if *pressed { 0.7 } else { *hover });
        painter.rect_filled(seg, radius(9), fill);
    }

    // Sliding indicator pill.
    let pill_x = rect.left() + active_t * seg_w;
    let pill = Rect::from_min_size(pos2(pill_x + 4.0, rect.top() + 4.0), vec2(seg_w - 8.0, height - 8.0));
    painter.rect_filled(pill, radius(9), Color32::from_rgba_unmultiplied_const(16, 185, 129, 60));
    painter.rect_stroke(pill, radius(9), Stroke::new(1.0, ACCENT), StrokeKind::Inside);

    for (i, label) in items.iter().enumerate() {
        let seg = Rect::from_min_size(pos2(rect.left() + i as f32 * seg_w, rect.top()), vec2(seg_w, height));
        let hover = hovers[i].0;
        let color = if i == *selected {
            TEXT_PRIMARY
        } else {
            mix(TEXT_MUTED, TEXT_PRIMARY, hover)
        };
        painter.text(
            seg.center(),
            Align2::CENTER_CENTER,
            *label,
            FontId::proportional(14.0),
            color,
        );
    }
}

// ---------------------------------------------------------------------------
// Icons (hand-drawn vectors, no font glyphs)
// ---------------------------------------------------------------------------

fn paint_arc(painter: &Painter, center: Pos2, r: f32, start_deg: f32, sweep_deg: f32, stroke: impl Into<Stroke>, segments: usize) {
    let stroke = stroke.into();
    let segments = segments.max(2);
    let mut prev = None;
    for i in 0..=segments {
        let a = (start_deg + sweep_deg * i as f32 / segments as f32).to_radians();
        let p = pos2(center.x + r * a.cos(), center.y + r * a.sin());
        if let Some(p0) = prev {
            painter.line_segment([p0, p], stroke);
        }
        prev = Some(p);
    }
}

/// Home icon (house outline + door).
pub fn paint_icon_home(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let s = size;
    let stroke = Stroke::new(1.8, color);
    painter.line_segment([pos2(center.x - s, center.y - s * 0.05), pos2(center.x, center.y - s)], stroke);
    painter.line_segment([pos2(center.x, center.y - s), pos2(center.x + s, center.y - s * 0.05)], stroke);
    let body = Rect::from_min_max(
        pos2(center.x - s * 0.6, center.y - s * 0.05),
        pos2(center.x + s * 0.6, center.y + s),
    );
    painter.rect_stroke(body, radius(2), stroke, StrokeKind::Inside);
    let door = Rect::from_min_max(pos2(center.x - s * 0.16, center.y + s * 0.35), pos2(center.x + s * 0.16, center.y + s));
    painter.rect_stroke(door, radius(2), stroke, StrokeKind::Inside);
}

/// Server rack icon (three shelves with status dots).
pub fn paint_icon_servers(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let stroke = Stroke::new(1.8, color);
    let w = size * 2.0;
    let h = size * 0.5;
    for i in 0..3 {
        let top = center.y - size * 1.2 + i as f32 * size * 1.0;
        let shelf = Rect::from_min_size(pos2(center.x - w * 0.5, top), vec2(w, h));
        painter.rect_stroke(shelf, radius(3), stroke, StrokeKind::Inside);
        painter.circle_filled(pos2(center.x - w * 0.25, top + h * 0.5), 1.6, color);
        painter.circle_filled(pos2(center.x + w * 0.25, top + h * 0.5), 1.6, color);
    }
}

/// Gear icon (circle + 8 spokes).
pub fn paint_icon_gear(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let stroke = Stroke::new(1.8, color);
    let inner = size * 0.45;
    let outer = size;
    for k in 0..8 {
        let a = (k as f32 / 8.0) * std::f32::consts::TAU;
        let (sin, cos) = a.sin_cos();
        painter.line_segment(
            [pos2(center.x + inner * cos, center.y + inner * sin), pos2(center.x + outer * cos, center.y + outer * sin)],
            stroke,
        );
    }
    painter.circle_stroke(center, inner, stroke);
}

/// Power icon (arc broken at the top + vertical bar).
pub fn paint_icon_power(painter: &Painter, center: Pos2, size: f32, color: Color32, stroke_w: f32) {
    let stroke = Stroke::new(stroke_w, color);
    let r = size * 0.5;
    // Arc covering right/bottom/left, leaving a gap centered at the top.
    paint_arc(painter, center, r, 300.0, 300.0, stroke, 48);
    painter.line_segment([pos2(center.x, center.y + r * 0.2), pos2(center.x, center.y - r * 1.02)], stroke);
}

/// Refresh icon (open circular arrow + arrowhead).
pub fn paint_icon_refresh(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let stroke = Stroke::new(2.0, color);
    let r = size * 0.5;
    paint_arc(painter, center, r, -60.0, 300.0, stroke, 40);
    let tip = pos2(center.x + r * (-60.0f32).to_radians().cos(), center.y + r * (-60.0f32).to_radians().sin());
    painter.line_segment([tip, pos2(tip.x - 4.0, tip.y - 4.0)], stroke);
    painter.line_segment([tip, pos2(tip.x - 4.0, tip.y + 4.0)], stroke);
}

/// Right chevron `>`.
pub fn paint_icon_chevron(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let stroke = Stroke::new(2.2, color);
    painter.line_segment([pos2(center.x - size * 0.3, center.y - size), pos2(center.x + size * 0.35, center.y)], stroke);
    painter.line_segment([pos2(center.x + size * 0.35, center.y), pos2(center.x - size * 0.3, center.y + size)], stroke);
}

/// QR code icon (rounded square + corner blocks).
pub fn paint_icon_qr(painter: &Painter, center: Pos2, size: f32, color: Color32) {
    let stroke = Stroke::new(1.8, color);
    let r = Rect::from_center_size(center, vec2(size * 2.0, size * 2.0));
    painter.rect_stroke(r, radius(2), stroke, StrokeKind::Inside);
    let block = size * 0.55;
    let off = size * 0.75;
    for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
        let c = pos2(center.x + off * dx, center.y + off * dy);
        painter.rect_filled(Rect::from_center_size(c, vec2(block, block)), radius(1), color);
    }
}
