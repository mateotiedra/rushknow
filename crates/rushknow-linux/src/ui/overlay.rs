use std::cell::RefCell;
use std::rc::Rc;

use gtk4::cairo;
use gtk4::gdk::{Cursor, Display};
use gtk4::graphene::Point;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, EventControllerMotion, Fixed,
    GestureDrag, Label, Orientation, Window,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use rushknow_core::config::{OverlayEdge, OverlayPosition};
use rushknow_core::session::SessionState;

use super::{
    apply_break_suggestion_class, apply_momentum_class, apply_pre_alert_class,
    apply_session_state_class, format_focus_block_progress, format_thinking_countdown,
    momentum_css_class, overlay_break_action, overlay_snooze_visible, session_ui_state,
    SessionUiSnapshot,
};

const EDGE_MARGIN: i32 = 12;
const FALLBACK_SCREEN_W: f64 = 1920.0;
const FALLBACK_SCREEN_H: f64 = 1080.0;

// Approximate rendered pill dimensions used for edge alignment and preview sizing
// before a widget has been allocated in a given orientation.
const VERTICAL_PILL_W: f64 = 72.0;
const VERTICAL_PILL_H: f64 = 184.0;
const HORIZONTAL_PILL_W: f64 = 206.0;
const HORIZONTAL_PILL_H: f64 = 70.0;

#[derive(Clone)]
pub struct OverlayCallbacks {
    pub on_toggle: Rc<dyn Fn()>,
    pub on_think: Rc<dyn Fn()>,
    pub on_break: Rc<dyn Fn()>,
    pub on_snooze: Rc<dyn Fn()>,
    pub on_maximize: Rc<dyn Fn()>,
    pub on_quit: Rc<dyn Fn()>,
    pub on_position_changed: Rc<dyn Fn(OverlayPosition)>,
}

struct DragPreview {
    window: Window,
    fixed: Fixed,
    pill: GtkBox,
}

impl DragPreview {
    fn new(app: &Application, pos: OverlayPosition, screen_w: f64, screen_h: f64) -> Self {
        let window = Window::builder()
            .application(app)
            .decorated(false)
            .resizable(false)
            .focusable(false)
            .build();
        window.add_css_class("rushknow-drag-canvas");

        window.init_layer_shell();
        window.set_namespace(Some("rushknow-drag-preview"));
        window.set_layer(Layer::Overlay);
        window.set_keyboard_mode(KeyboardMode::None);
        window.set_exclusive_zone(-1);
        for edge in [Edge::Top, Edge::Bottom, Edge::Left, Edge::Right] {
            window.set_anchor(edge, true);
            window.set_margin(edge, 0);
        }

        // Empty input region so the preview overlay never steals pointer events
        // or interrupts Wayland's implicit pointer grab on the real overlay handle.
        window.connect_realize(|win| {
            if let Some(surface) = win.surface() {
                surface.set_input_region(&cairo::Region::create());
            }
        });

        let fixed = Fixed::new();
        let pill = GtkBox::new(Orientation::Horizontal, 0);
        pill.add_css_class("rushknow-drag-preview");
        let (pw, ph) = pill_size_for_edge(pos.edge);
        pill.set_size_request(pw as i32, ph as i32);
        let (px, py) = position_to_window_origin(pos, screen_w, screen_h, pw, ph);
        fixed.put(&pill, px, py);

        window.set_child(Some(&fixed));
        window.present();

        if let Some(surface) = window.surface() {
            surface.set_input_region(&cairo::Region::create());
        }

        Self { window, fixed, pill }
    }

    fn update(&self, pos: OverlayPosition, screen_w: f64, screen_h: f64) {
        let (pw, ph) = pill_size_for_edge(pos.edge);
        self.pill.set_size_request(pw as i32, ph as i32);
        let (px, py) = position_to_window_origin(pos, screen_w, screen_h, pw, ph);
        self.fixed.move_(&self.pill, px, py);
    }

    fn close(self) {
        self.window.close();
    }
}

struct DragState {
    pointer_start_screen: (f64, f64),
    pending_position: OverlayPosition,
    preview: Option<DragPreview>,
}

pub struct OverlayWindow {
    window: ApplicationWindow,
    container: GtkBox,
    state_label: Label,
    block_label: Label,
    toggle_btn: Button,
    break_btn: Button,
    snooze_btn: Button,
}

impl OverlayWindow {
    pub fn new(
        app: &Application,
        initial_position: OverlayPosition,
        callbacks: OverlayCallbacks,
    ) -> Self {
        let window = ApplicationWindow::builder()
            .application(app)
            .title("Rushknow")
            .decorated(false)
            .resizable(false)
            .build();
        window.add_css_class("rushknow-overlay-window");

        // Configure wlr-layer-shell: float above slides, never steal keyboard focus.
        window.init_layer_shell();
        window.set_namespace(Some("rushknow"));
        window.set_layer(Layer::Overlay);
        window.set_keyboard_mode(KeyboardMode::None);
        window.set_exclusive_zone(-1);

        let container = GtkBox::new(Orientation::Vertical, 4);
        container.add_css_class("rushknow-overlay");
        container.add_css_class("state-idle");
        container.set_halign(Align::Center);
        container.set_valign(Align::Center);

        let motion = EventControllerMotion::new();
        {
            let container_enter = container.clone();
            motion.connect_enter(move |_, _, _| {
                container_enter.add_css_class("is-hovered");
            });
        }
        {
            let container_leave = container.clone();
            motion.connect_leave(move |_| {
                container_leave.remove_css_class("is-hovered");
            });
        }
        container.add_controller(motion);

        // Top header stays horizontal regardless of edge orientation so the close
        // button always sits in the top-right corner like a standard window.
        let header_row = GtkBox::new(Orientation::Horizontal, 4);
        header_row.add_css_class("rushknow-overlay-header");
        header_row.set_hexpand(true);

        let drag_area = GtkBox::new(Orientation::Horizontal, 0);
        drag_area.set_hexpand(true);
        drag_area.set_halign(Align::Fill);
        drag_area.set_valign(Align::Center);
        if let Some(cursor) = Cursor::from_name("grab", None) {
            drag_area.set_cursor(Some(&cursor));
        }

        let drag_handle = Label::new(Some("⋮⋮"));
        drag_handle.add_css_class("rushknow-drag-handle");
        drag_handle.set_halign(Align::Start);
        drag_handle.set_tooltip_text(Some("Glisser pour déplacer sur un bord"));
        drag_area.append(&drag_handle);
        header_row.append(&drag_area);

        let quit_btn = Button::with_label("✕");
        quit_btn.add_css_class("rushknow-btn-close-corner");
        quit_btn.set_halign(Align::End);
        quit_btn.set_valign(Align::Start);
        quit_btn.set_tooltip_text(Some("Quitter Rushknow"));
        {
            let on_quit = Rc::clone(&callbacks.on_quit);
            quit_btn.connect_clicked(move |_| (on_quit)());
        }
        header_row.append(&quit_btn);
        container.append(&header_row);

        let content_box = GtkBox::new(orientation_for_edge(initial_position.edge), 6);
        content_box.set_halign(Align::Center);
        content_box.set_valign(Align::Center);

        let state_dot = GtkBox::new(Orientation::Horizontal, 0);
        state_dot.add_css_class("rushknow-state-dot");
        state_dot.set_halign(Align::Center);
        state_dot.set_valign(Align::Center);
        content_box.append(&state_dot);

        let state_label = Label::new(Some("Prêt"));
        state_label.add_css_class("rushknow-state-label");
        content_box.append(&state_label);

        let block_label = Label::new(None);
        block_label.add_css_class("rushknow-block-label");
        block_label.set_visible(false);
        content_box.append(&block_label);

        let toggle_btn = Button::with_label("▶");
        toggle_btn.add_css_class("rushknow-btn");
        toggle_btn.add_css_class("rushknow-btn-primary");
        toggle_btn.set_tooltip_text(Some("Démarrer / Pause"));
        {
            let on_toggle = Rc::clone(&callbacks.on_toggle);
            toggle_btn.connect_clicked(move |_| (on_toggle)());
        }
        content_box.append(&toggle_btn);

        let think_btn = Button::with_label("💭");
        think_btn.add_css_class("rushknow-btn");
        think_btn.add_css_class("rushknow-btn-think");
        think_btn.set_tooltip_text(Some("Fenêtre de réflexion (silence borné)"));
        {
            let on_think = Rc::clone(&callbacks.on_think);
            think_btn.connect_clicked(move |_| (on_think)());
        }
        content_box.append(&think_btn);

        let break_btn = Button::with_label("☕");
        break_btn.add_css_class("rushknow-btn");
        break_btn.add_css_class("rushknow-btn-break");
        break_btn.set_tooltip_text(Some("Prendre une pause"));
        break_btn.set_visible(false);
        {
            let on_break = Rc::clone(&callbacks.on_break);
            break_btn.connect_clicked(move |_| (on_break)());
        }
        content_box.append(&break_btn);

        let snooze_btn = Button::with_label("⏱");
        snooze_btn.add_css_class("rushknow-btn");
        snooze_btn.add_css_class("rushknow-btn-snooze");
        snooze_btn.set_tooltip_text(Some("Reporter la pause (snooze)"));
        snooze_btn.set_visible(false);
        {
            let on_snooze = Rc::clone(&callbacks.on_snooze);
            snooze_btn.connect_clicked(move |_| (on_snooze)());
        }
        content_box.append(&snooze_btn);

        let maximize_btn = Button::with_label("□");
        maximize_btn.add_css_class("rushknow-btn");
        maximize_btn.add_css_class("rushknow-btn-maximize");
        maximize_btn.set_tooltip_text(Some("Maximiser (ouvrir le menu Rushknow)"));
        {
            let on_maximize = Rc::clone(&callbacks.on_maximize);
            maximize_btn.connect_clicked(move |_| (on_maximize)());
        }
        content_box.append(&maximize_btn);

        container.append(&content_box);
        window.set_child(Some(&container));

        let position = Rc::new(RefCell::new(clamp_position(initial_position)));
        apply_layer_position(&window, &content_box, *position.borrow());

        // Drag via a full-screen transparent preview window so the real layer-shell
        // surface stays stationary during the drag and Wayland delivers 1:1 pointer deltas.
        let drag = GestureDrag::new();
        let drag_state: Rc<RefCell<Option<DragState>>> = Rc::new(RefCell::new(None));

        {
            let app_weak = app.downgrade();
            let win_weak = window.downgrade();
            let drag_area_clone = drag_area.clone();
            let pos_ref = Rc::clone(&position);
            let drag_state = Rc::clone(&drag_state);
            drag.connect_drag_begin(move |_, start_x, start_y| {
                let (Some(app), Some(win)) = (app_weak.upgrade(), win_weak.upgrade()) else {
                    return;
                };
                let (screen_w, screen_h) = monitor_size();
                let current = *pos_ref.borrow();
                let (win_w, win_h) = current_window_size(&win, current.edge);
                let (win_x, win_y) =
                    position_to_window_origin(current, screen_w, screen_h, win_w, win_h);

                let (local_x, local_y) = drag_area_clone
                    .compute_point(&win, &Point::new(start_x as f32, start_y as f32))
                    .map(|pt| (pt.x() as f64, pt.y() as f64))
                    .unwrap_or((start_x, start_y));

                let preview = DragPreview::new(&app, current, screen_w, screen_h);
                win.set_opacity(0.25);

                *drag_state.borrow_mut() = Some(DragState {
                    pointer_start_screen: (win_x + local_x, win_y + local_y),
                    pending_position: current,
                    preview: Some(preview),
                });
            });
        }

        {
            let drag_state = Rc::clone(&drag_state);
            drag.connect_drag_update(move |_, dx, dy| {
                let mut state_guard = drag_state.borrow_mut();
                let Some(state) = state_guard.as_mut() else {
                    return;
                };
                let (screen_w, screen_h) = monitor_size();
                let cursor_x = state.pointer_start_screen.0 + dx;
                let cursor_y = state.pointer_start_screen.1 + dy;
                let next_pos = screen_xy_to_position(cursor_x, cursor_y, screen_w, screen_h);
                state.pending_position = next_pos;
                if let Some(preview) = &state.preview {
                    preview.update(next_pos, screen_w, screen_h);
                }
            });
        }

        let finish_drag = {
            let win_weak = window.downgrade();
            let content_clone = content_box.clone();
            let pos_ref = Rc::clone(&position);
            let drag_state = Rc::clone(&drag_state);
            let on_pos = Rc::clone(&callbacks.on_position_changed);
            Rc::new(move |commit: bool| {
                let Some(mut state) = drag_state.borrow_mut().take() else {
                    return;
                };
                if let Some(preview) = state.preview.take() {
                    preview.close();
                }
                if let Some(win) = win_weak.upgrade() {
                    win.set_opacity(1.0);
                    if commit {
                        let final_pos = state.pending_position;
                        *pos_ref.borrow_mut() = final_pos;
                        apply_layer_position(&win, &content_clone, final_pos);
                        (on_pos)(final_pos);
                    }
                }
            })
        };

        {
            let finish = Rc::clone(&finish_drag);
            drag.connect_drag_end(move |_, _, _| {
                finish(true);
            });
        }

        {
            let finish = Rc::clone(&finish_drag);
            drag.connect_cancel(move |_, _| {
                finish(false);
            });
        }

        drag_area.add_controller(drag);

        window.present();

        Self {
            window,
            container,
            state_label,
            block_label,
            toggle_btn,
            break_btn,
            snooze_btn,
        }
    }

    pub fn update(&self, snapshot: &SessionUiSnapshot) {
        let meta = session_ui_state(snapshot.state);
        apply_session_state_class(&self.container, meta.css_class);
        apply_pre_alert_class(&self.container, snapshot.is_pre_alert);
        apply_break_suggestion_class(&self.container, snapshot.break_suggestion);
        apply_momentum_class(
            &self.container,
            momentum_css_class(
                snapshot.state,
                snapshot.burst_momentum,
                snapshot.in_speech_burst,
            ),
        );
        if snapshot.state == SessionState::Thinking {
            if let Some(remaining) = snapshot.thinking_remaining {
                self.state_label
                    .set_text(&format_thinking_countdown(remaining));
            } else {
                self.state_label.set_text(meta.label);
            }
        } else if snapshot.state == SessionState::OnBreak {
            if let Some(remaining) = snapshot.break_remaining {
                self.state_label
                    .set_text(&format_thinking_countdown(remaining));
            } else {
                self.state_label.set_text(meta.label);
            }
        } else {
            self.state_label.set_text(meta.label);
        }

        if snapshot.focus_enabled && snapshot.focus_block_number > 0 && snapshot.state != SessionState::Idle {
            self.block_label.set_text(&format_focus_block_progress(
                snapshot.focus_block_number,
                snapshot.focus_block_elapsed,
                snapshot.focus_block_target,
            ));
            self.block_label.set_visible(true);
        } else {
            self.block_label.set_visible(false);
        }

        if let Some((icon, tooltip)) = overlay_break_action(
            snapshot.focus_enabled,
            snapshot.state,
            snapshot.break_suggestion,
        )
        {
            self.break_btn.set_label(icon);
            self.break_btn.set_tooltip_text(Some(tooltip));
            self.break_btn.set_visible(true);
        } else {
            self.break_btn.set_visible(false);
        }
        self.snooze_btn
            .set_visible(overlay_snooze_visible(snapshot.break_suggestion));

        self.toggle_btn.set_label(meta.compact_toggle_icon);
    }

    pub fn present(&self) {
        self.window.present();
    }

    pub fn close(&self) {
        self.window.close();
    }
}

fn orientation_for_edge(edge: OverlayEdge) -> Orientation {
    match edge {
        OverlayEdge::Left | OverlayEdge::Right => Orientation::Vertical,
        OverlayEdge::Top | OverlayEdge::Bottom => Orientation::Horizontal,
    }
}

fn pill_size_for_edge(edge: OverlayEdge) -> (f64, f64) {
    match edge {
        OverlayEdge::Left | OverlayEdge::Right => (VERTICAL_PILL_W, VERTICAL_PILL_H),
        OverlayEdge::Top | OverlayEdge::Bottom => (HORIZONTAL_PILL_W, HORIZONTAL_PILL_H),
    }
}

fn current_window_size(window: &ApplicationWindow, edge: OverlayEdge) -> (f64, f64) {
    let w = window.width();
    let h = window.height();
    if w > 0 && h > 0 {
        (w as f64, h as f64)
    } else {
        pill_size_for_edge(edge)
    }
}

fn apply_layer_position(window: &ApplicationWindow, content_box: &GtkBox, pos: OverlayPosition) {
    let clamped = clamp_position(pos);
    let (screen_w, screen_h) = monitor_size();

    let new_orientation = orientation_for_edge(clamped.edge);
    let orientation_changed = content_box.orientation() != new_orientation;
    content_box.set_orientation(new_orientation);

    if orientation_changed {
        window.set_default_size(-1, -1);
    }

    let (win_w, win_h) = if orientation_changed {
        pill_size_for_edge(clamped.edge)
    } else {
        current_window_size(window, clamped.edge)
    };
    let (origin_x, origin_y) =
        position_to_window_origin(clamped, screen_w, screen_h, win_w, win_h);

    // Reset all anchors first.
    for edge in [Edge::Left, Edge::Right, Edge::Top, Edge::Bottom] {
        window.set_anchor(edge, false);
        window.set_margin(edge, 0);
    }

    match clamped.edge {
        OverlayEdge::Left => {
            window.set_anchor(Edge::Left, true);
            window.set_anchor(Edge::Top, true);
            window.set_margin(Edge::Left, EDGE_MARGIN);
            window.set_margin(Edge::Top, origin_y.round() as i32);
        }
        OverlayEdge::Right => {
            window.set_anchor(Edge::Right, true);
            window.set_anchor(Edge::Top, true);
            window.set_margin(Edge::Right, EDGE_MARGIN);
            window.set_margin(Edge::Top, origin_y.round() as i32);
        }
        OverlayEdge::Top => {
            window.set_anchor(Edge::Top, true);
            window.set_anchor(Edge::Left, true);
            window.set_margin(Edge::Top, EDGE_MARGIN);
            window.set_margin(Edge::Left, origin_x.round() as i32);
        }
        OverlayEdge::Bottom => {
            window.set_anchor(Edge::Bottom, true);
            window.set_anchor(Edge::Left, true);
            window.set_margin(Edge::Bottom, EDGE_MARGIN);
            window.set_margin(Edge::Left, origin_x.round() as i32);
        }
    }
}

fn clamp_position(pos: OverlayPosition) -> OverlayPosition {
    OverlayPosition {
        edge: pos.edge,
        offset: pos.offset.clamp(0.05, 0.95),
    }
}

fn monitor_size() -> (f64, f64) {
    if let Some(display) = Display::default() {
        let monitors = display.monitors();
        if let Some(item) = monitors.item(0) {
            if let Ok(monitor) = item.downcast::<gtk4::gdk::Monitor>() {
                let geom = monitor.geometry();
                if geom.width() > 0 && geom.height() > 0 {
                    return (geom.width() as f64, geom.height() as f64);
                }
            }
        }
    }
    (FALLBACK_SCREEN_W, FALLBACK_SCREEN_H)
}

/// Computes the exact screen top-left `(x, y)` origin for an overlay pill of size
/// `(win_w, win_h)` at `pos`. Shared by both `apply_layer_position` and the drag
/// preview so the preview matches the final snapped placement pixel for pixel.
fn position_to_window_origin(
    pos: OverlayPosition,
    screen_w: f64,
    screen_h: f64,
    win_w: f64,
    win_h: f64,
) -> (f64, f64) {
    let clamped = clamp_position(pos);
    let margin = EDGE_MARGIN as f64;
    let max_x = (screen_w - win_w - margin).max(margin);
    let max_y = (screen_h - win_h - margin).max(margin);

    match clamped.edge {
        OverlayEdge::Left => {
            let y = ((screen_h - win_h).max(0.0) * clamped.offset).clamp(margin, max_y);
            (margin, y)
        }
        OverlayEdge::Right => {
            let x = (screen_w - win_w - margin).max(margin);
            let y = ((screen_h - win_h).max(0.0) * clamped.offset).clamp(margin, max_y);
            (x, y)
        }
        OverlayEdge::Top => {
            let x = ((screen_w - win_w).max(0.0) * clamped.offset).clamp(margin, max_x);
            (x, margin)
        }
        OverlayEdge::Bottom => {
            let x = ((screen_w - win_w).max(0.0) * clamped.offset).clamp(margin, max_x);
            let y = (screen_h - win_h - margin).max(margin);
            (x, y)
        }
    }
}

/// Snaps a screen cursor `(x, y)` to the nearest edge using normalized distances
/// so all 4 edges are symmetric and effortless to reach on widescreen monitors.
fn screen_xy_to_position(x: f64, y: f64, w: f64, h: f64) -> OverlayPosition {
    let safe_w = w.max(1.0);
    let safe_h = h.max(1.0);
    let cx = x.clamp(0.0, safe_w);
    let cy = y.clamp(0.0, safe_h);

    let norm_left = cx / safe_w;
    let norm_right = (safe_w - cx) / safe_w;
    let norm_top = cy / safe_h;
    let norm_bottom = (safe_h - cy) / safe_h;

    let min_d = norm_left.min(norm_right).min(norm_top).min(norm_bottom);

    let (edge, offset) = if (min_d - norm_left).abs() < f64::EPSILON {
        (OverlayEdge::Left, cy / safe_h)
    } else if (min_d - norm_right).abs() < f64::EPSILON {
        (OverlayEdge::Right, cy / safe_h)
    } else if (min_d - norm_top).abs() < f64::EPSILON {
        (OverlayEdge::Top, cx / safe_w)
    } else {
        (OverlayEdge::Bottom, cx / safe_w)
    };

    clamp_position(OverlayPosition { edge, offset })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_to_nearest_edge_normalized_quadrants() {
        // Widescreen 1920x1080: normalized distance gives Top/Bottom symmetric reach.
        let left = screen_xy_to_position(120.0, 540.0, 1920.0, 1080.0);
        assert_eq!(left.edge, OverlayEdge::Left);
        assert!((left.offset - 0.5).abs() < 0.01);

        let right = screen_xy_to_position(1800.0, 270.0, 1920.0, 1080.0);
        assert_eq!(right.edge, OverlayEdge::Right);
        assert!((right.offset - 0.25).abs() < 0.01);

        // At (960, 200): norm_top = 0.185 < norm_left = 0.5 -> Top
        let top = screen_xy_to_position(960.0, 200.0, 1920.0, 1080.0);
        assert_eq!(top.edge, OverlayEdge::Top);
        assert!((top.offset - 0.5).abs() < 0.01);

        // At (400, 100): norm_top = 0.093 < norm_left = 0.208 -> Top
        let upper_left_top = screen_xy_to_position(400.0, 100.0, 1920.0, 1080.0);
        assert_eq!(upper_left_top.edge, OverlayEdge::Top);

        // At (960, 880): norm_bottom = 0.185 -> Bottom
        let bottom = screen_xy_to_position(960.0, 880.0, 1920.0, 1080.0);
        assert_eq!(bottom.edge, OverlayEdge::Bottom);
        assert!((bottom.offset - 0.5).abs() < 0.01);
    }

    #[test]
    fn position_to_window_origin_aligns_all_four_edges() {
        let (sw, sh) = (1920.0, 1080.0);
        let m = EDGE_MARGIN as f64;

        let (lx, ly) = position_to_window_origin(
            OverlayPosition {
                edge: OverlayEdge::Left,
                offset: 0.5,
            },
            sw,
            sh,
            VERTICAL_PILL_W,
            VERTICAL_PILL_H,
        );
        assert_eq!(lx, m);
        assert!((ly - (sh - VERTICAL_PILL_H) * 0.5).abs() < f64::EPSILON);

        let (rx, ry) = position_to_window_origin(
            OverlayPosition {
                edge: OverlayEdge::Right,
                offset: 0.5,
            },
            sw,
            sh,
            VERTICAL_PILL_W,
            VERTICAL_PILL_H,
        );
        assert!((rx - (sw - VERTICAL_PILL_W - m)).abs() < f64::EPSILON);
        assert!((ry - (sh - VERTICAL_PILL_H) * 0.5).abs() < f64::EPSILON);

        let (tx, ty) = position_to_window_origin(
            OverlayPosition {
                edge: OverlayEdge::Top,
                offset: 0.5,
            },
            sw,
            sh,
            HORIZONTAL_PILL_W,
            HORIZONTAL_PILL_H,
        );
        assert!((tx - (sw - HORIZONTAL_PILL_W) * 0.5).abs() < f64::EPSILON);
        assert_eq!(ty, m);

        let (bx, by) = position_to_window_origin(
            OverlayPosition {
                edge: OverlayEdge::Bottom,
                offset: 0.5,
            },
            sw,
            sh,
            HORIZONTAL_PILL_W,
            HORIZONTAL_PILL_H,
        );
        assert!((bx - (sw - HORIZONTAL_PILL_W) * 0.5).abs() < f64::EPSILON);
        assert!((by - (sh - HORIZONTAL_PILL_H - m)).abs() < f64::EPSILON);
    }
}
