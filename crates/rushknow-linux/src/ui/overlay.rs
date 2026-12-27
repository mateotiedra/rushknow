use std::cell::RefCell;
use std::rc::Rc;

use gtk4::gdk::Display;
use gtk4::prelude::*;
use gtk4::{
    Align, Application, ApplicationWindow, Box as GtkBox, Button, GestureDrag, Label, Orientation,
    ProgressBar,
};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};
use rushknow_core::config::{OverlayEdge, OverlayPosition};
use rushknow_core::session::SessionState;

const EDGE_MARGIN: i32 = 12;
const FALLBACK_SCREEN_W: f64 = 1920.0;
const FALLBACK_SCREEN_H: f64 = 1080.0;

#[derive(Clone)]
pub struct OverlayCallbacks {
    pub on_toggle: Rc<dyn Fn()>,
    pub on_stop: Rc<dyn Fn()>,
    pub on_settings: Rc<dyn Fn()>,
    pub on_position_changed: Rc<dyn Fn(OverlayPosition)>,
}

pub struct OverlayWindow {
    window: ApplicationWindow,
    container: GtkBox,
    state_label: Label,
    budget_bar: ProgressBar,
    budget_label: Label,
    toggle_btn: Button,
    stop_btn: Button,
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

        let container = GtkBox::new(orientation_for_edge(initial_position.edge), 6);
        container.add_css_class("rushknow-overlay");
        container.add_css_class("state-idle");
        container.set_halign(Align::Center);
        container.set_valign(Align::Center);

        let drag_handle = Label::new(Some("⋮⋮"));
        drag_handle.add_css_class("rushknow-drag-handle");
        drag_handle.set_tooltip_text(Some("Glisser pour déplacer sur un bord"));
        container.append(&drag_handle);

        let state_dot = GtkBox::new(Orientation::Horizontal, 0);
        state_dot.add_css_class("rushknow-state-dot");
        state_dot.set_halign(Align::Center);
        state_dot.set_valign(Align::Center);
        container.append(&state_dot);

        let state_label = Label::new(Some("Prêt"));
        state_label.add_css_class("rushknow-state-label");
        container.append(&state_label);

        let budget_bar = ProgressBar::new();
        budget_bar.add_css_class("rushknow-budget");
        configure_budget_bar(&budget_bar, initial_position.edge);
        container.append(&budget_bar);

        let budget_label = Label::new(Some("0s"));
        budget_label.add_css_class("rushknow-budget-label");
        container.append(&budget_label);

        let toggle_btn = Button::with_label("▶");
        toggle_btn.add_css_class("rushknow-btn");
        toggle_btn.add_css_class("rushknow-btn-primary");
        toggle_btn.set_tooltip_text(Some("Démarrer / Pause"));
        {
            let on_toggle = Rc::clone(&callbacks.on_toggle);
            toggle_btn.connect_clicked(move |_| (on_toggle)());
        }
        container.append(&toggle_btn);

        let stop_btn = Button::with_label("■");
        stop_btn.add_css_class("rushknow-btn");
        stop_btn.add_css_class("rushknow-btn-stop");
        stop_btn.set_tooltip_text(Some("Arrêter la session"));
        stop_btn.set_sensitive(false);
        {
            let on_stop = Rc::clone(&callbacks.on_stop);
            stop_btn.connect_clicked(move |_| (on_stop)());
        }
        container.append(&stop_btn);

        let settings_btn = Button::with_label("⚙");
        settings_btn.add_css_class("rushknow-btn");
        settings_btn.set_tooltip_text(Some("Réglages"));
        {
            let on_settings = Rc::clone(&callbacks.on_settings);
            settings_btn.connect_clicked(move |_| (on_settings)());
        }
        container.append(&settings_btn);

        window.set_child(Some(&container));

        let position = Rc::new(RefCell::new(clamp_position(initial_position)));
        apply_layer_position(&window, &container, &budget_bar, *position.borrow());

        // Enable dragging along any of the 4 screen edges via the handle.
        let drag = GestureDrag::new();
        let drag_start_xy = Rc::new(RefCell::new((0.0_f64, 0.0_f64)));

        {
            let start_xy = Rc::clone(&drag_start_xy);
            let pos_ref = Rc::clone(&position);
            drag.connect_drag_begin(move |_, _, _| {
                let (screen_w, screen_h) = monitor_size();
                let current = *pos_ref.borrow();
                *start_xy.borrow_mut() = position_to_screen_xy(current, screen_w, screen_h);
            });
        }

        {
            let start_xy = Rc::clone(&drag_start_xy);
            let pos_ref = Rc::clone(&position);
            let win_weak = window.downgrade();
            let container_clone = container.clone();
            let bar_clone = budget_bar.clone();
            drag.connect_drag_update(move |_, dx, dy| {
                let Some(win) = win_weak.upgrade() else {
                    return;
                };
                let (screen_w, screen_h) = monitor_size();
                let (sx, sy) = *start_xy.borrow();
                let next_pos = screen_xy_to_position(sx + dx, sy + dy, screen_w, screen_h);
                if next_pos != *pos_ref.borrow() {
                    *pos_ref.borrow_mut() = next_pos;
                    apply_layer_position(&win, &container_clone, &bar_clone, next_pos);
                }
            });
        }

        {
            let pos_ref = Rc::clone(&position);
            let on_pos = Rc::clone(&callbacks.on_position_changed);
            drag.connect_drag_end(move |_, _, _| {
                (on_pos)(*pos_ref.borrow());
            });
        }

        drag_handle.add_controller(drag);

        window.present();

        Self {
            window,
            container,
            state_label,
            budget_bar,
            budget_label,
            toggle_btn,
            stop_btn,
        }
    }

    pub fn update(&self, state: SessionState, budget_ratio: f64, remaining_secs: f64) {
        for class in [
            "state-idle",
            "state-listening",
            "state-speaking",
            "state-nudging",
            "state-paused",
        ] {
            self.container.remove_css_class(class);
        }

        let (css_class, label_text, toggle_icon, stop_enabled) = match state {
            SessionState::Idle => ("state-idle", "Prêt", "▶", false),
            SessionState::Listening => ("state-listening", "Écoute", "⏸", true),
            SessionState::Speaking => ("state-speaking", "Parole", "⏸", true),
            SessionState::Nudging => ("state-nudging", "Relance", "⏸", true),
            SessionState::Paused => ("state-paused", "En pause", "▶", true),
        };

        self.container.add_css_class(css_class);
        self.state_label.set_text(label_text);
        self.toggle_btn.set_label(toggle_icon);
        self.stop_btn.set_sensitive(stop_enabled);

        let clamped = budget_ratio.clamp(0.0, 1.0);
        self.budget_bar.set_fraction(clamped);
        let secs = remaining_secs.max(0.0).ceil() as u64;
        self.budget_label.set_text(&format!("{secs}s"));
    }

    pub fn present(&self) {
        self.window.present();
    }
}

fn orientation_for_edge(edge: OverlayEdge) -> Orientation {
    match edge {
        OverlayEdge::Left | OverlayEdge::Right => Orientation::Vertical,
        OverlayEdge::Top | OverlayEdge::Bottom => Orientation::Horizontal,
    }
}

fn configure_budget_bar(bar: &ProgressBar, edge: OverlayEdge) {
    match edge {
        OverlayEdge::Left | OverlayEdge::Right => {
            bar.set_orientation(Orientation::Vertical);
            bar.set_inverted(true);
            bar.set_size_request(8, 72);
        }
        OverlayEdge::Top | OverlayEdge::Bottom => {
            bar.set_orientation(Orientation::Horizontal);
            bar.set_inverted(false);
            bar.set_size_request(72, 8);
        }
    }
}

fn apply_layer_position(
    window: &ApplicationWindow,
    container: &GtkBox,
    budget_bar: &ProgressBar,
    pos: OverlayPosition,
) {
    let clamped = clamp_position(pos);
    let (screen_w, screen_h) = monitor_size();

    container.set_orientation(orientation_for_edge(clamped.edge));
    configure_budget_bar(budget_bar, clamped.edge);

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
            let top = ((screen_h - 220.0).max(0.0) * clamped.offset).round() as i32;
            window.set_margin(Edge::Top, top.max(EDGE_MARGIN));
        }
        OverlayEdge::Right => {
            window.set_anchor(Edge::Right, true);
            window.set_anchor(Edge::Top, true);
            window.set_margin(Edge::Right, EDGE_MARGIN);
            let top = ((screen_h - 220.0).max(0.0) * clamped.offset).round() as i32;
            window.set_margin(Edge::Top, top.max(EDGE_MARGIN));
        }
        OverlayEdge::Top => {
            window.set_anchor(Edge::Top, true);
            window.set_anchor(Edge::Left, true);
            window.set_margin(Edge::Top, EDGE_MARGIN);
            let left = ((screen_w - 280.0).max(0.0) * clamped.offset).round() as i32;
            window.set_margin(Edge::Left, left.max(EDGE_MARGIN));
        }
        OverlayEdge::Bottom => {
            window.set_anchor(Edge::Bottom, true);
            window.set_anchor(Edge::Left, true);
            window.set_margin(Edge::Bottom, EDGE_MARGIN);
            let left = ((screen_w - 280.0).max(0.0) * clamped.offset).round() as i32;
            window.set_margin(Edge::Left, left.max(EDGE_MARGIN));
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

fn position_to_screen_xy(pos: OverlayPosition, w: f64, h: f64) -> (f64, f64) {
    match pos.edge {
        OverlayEdge::Left => (EDGE_MARGIN as f64, h * pos.offset),
        OverlayEdge::Right => (w - EDGE_MARGIN as f64, h * pos.offset),
        OverlayEdge::Top => (w * pos.offset, EDGE_MARGIN as f64),
        OverlayEdge::Bottom => (w * pos.offset, h - EDGE_MARGIN as f64),
    }
}

fn screen_xy_to_position(x: f64, y: f64, w: f64, h: f64) -> OverlayPosition {
    let cx = x.clamp(0.0, w);
    let cy = y.clamp(0.0, h);

    let d_left = cx;
    let d_right = (w - cx).max(0.0);
    let d_top = cy;
    let d_bottom = (h - cy).max(0.0);

    let min_d = d_left.min(d_right).min(d_top).min(d_bottom);

    let (edge, offset) = if (min_d - d_left).abs() < f64::EPSILON {
        (OverlayEdge::Left, cy / h.max(1.0))
    } else if (min_d - d_right).abs() < f64::EPSILON {
        (OverlayEdge::Right, cy / h.max(1.0))
    } else if (min_d - d_top).abs() < f64::EPSILON {
        (OverlayEdge::Top, cx / w.max(1.0))
    } else {
        (OverlayEdge::Bottom, cx / w.max(1.0))
    };

    clamp_position(OverlayPosition { edge, offset })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_to_nearest_edge() {
        let p = screen_xy_to_position(10.0, 540.0, 1920.0, 1080.0);
        assert_eq!(p.edge, OverlayEdge::Left);
        assert!((p.offset - 0.5).abs() < 0.01);

        let p = screen_xy_to_position(1910.0, 270.0, 1920.0, 1080.0);
        assert_eq!(p.edge, OverlayEdge::Right);
        assert!((p.offset - 0.25).abs() < 0.01);

        let p = screen_xy_to_position(960.0, 5.0, 1920.0, 1080.0);
        assert_eq!(p.edge, OverlayEdge::Top);
        assert!((p.offset - 0.5).abs() < 0.01);

        let p = screen_xy_to_position(960.0, 1075.0, 1920.0, 1080.0);
        assert_eq!(p.edge, OverlayEdge::Bottom);
        assert!((p.offset - 0.5).abs() < 0.01);
    }
}
