#![allow(dead_code)] // shortcut: wired in next
//! Minimap column painted from precomputed runs; geometry lives in minimap.rs.

use crate::minimap::{MINI_CHAR_W, MINI_LH};
use gpui::{
    App, Bounds, DispatchPhase, ElementId, GlobalElementId, Hitbox, HitboxBehavior, Hsla, LayoutId,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, Pixels, Style, Window,
    fill, hsla, point, prelude::*, px, relative, size,
};
use std::{cell::Cell, rc::Rc};

const WIDTH: f32 = 100.;
const RUN_H: f32 = 1.5;
const RUN_ALPHA: f32 = 0.6;
const THUMB_ALPHA: f32 = 0.08;
const THUMB_ACTIVE_ALPHA: f32 = 0.14;

pub type PressFn = Rc<dyn Fn(f32, bool, &mut Window, &mut App)>;
pub type DragFn = Rc<dyn Fn(f32, &mut Window, &mut App)>;

/// Rebuilt every frame from caller data. `drag` must be owned by the caller so a drag survives
/// across frames: it holds the press y while the left button is down.
pub struct MinimapView {
    /// (start_col, len, color) runs; rows[i] is line first_line + i.
    pub rows: Vec<Vec<(usize, usize, Hsla)>>,
    pub first_line: usize,
    /// Minimap::offset: how far the content is scrolled up, in minimap px.
    pub offset: f32,
    /// Minimap::thumb: (top, height) in minimap px, already viewport-relative.
    pub thumb: (f32, f32),
    /// (y in minimap px, press was on the thumb).
    pub on_press: PressFn,
    /// dy in minimap px since the press.
    pub on_drag: DragFn,
    pub drag: Rc<Cell<Option<f32>>>,
}

pub struct MinimapPrepaint {
    hitbox: Hitbox,
    quads: Vec<PaintQuad>,
}

impl Element for MinimapView {
    type RequestLayoutState = ();
    type PrepaintState = MinimapPrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = px(WIDTH).into();
        style.size.height = relative(1.).into();
        style.flex_shrink = 0.;
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        _: &mut App,
    ) -> MinimapPrepaint {
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let h = f32::from(bounds.size.height);
        let mut quads = Vec::new();
        for (i, row) in self.rows.iter().enumerate() {
            let y = (self.first_line + i) as f32 * MINI_LH - self.offset;
            if y + RUN_H < 0. || y > h {
                continue;
            }
            for &(col, len, color) in row {
                let x = col as f32 * MINI_CHAR_W;
                if x >= WIDTH {
                    continue;
                }
                quads.push(fill(
                    Bounds::new(
                        bounds.origin + point(px(x), px(y)),
                        size(px(len as f32 * MINI_CHAR_W), px(RUN_H)),
                    ),
                    color.opacity(RUN_ALPHA),
                ));
            }
        }
        let alpha = if self.drag.get().is_some() {
            THUMB_ACTIVE_ALPHA
        } else {
            THUMB_ALPHA
        };
        quads.push(fill(
            Bounds::new(
                bounds.origin + point(px(0.), px(self.thumb.0)),
                size(bounds.size.width, px(self.thumb.1)),
            ),
            hsla(0., 0., 1., alpha),
        ));
        MinimapPrepaint { hitbox, quads }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        p: &mut MinimapPrepaint,
        window: &mut Window,
        _: &mut App,
    ) {
        window.with_content_mask(Some(gpui::ContentMask { bounds }), |window| {
            for q in p.quads.drain(..) {
                window.paint_quad(q);
            }
        });

        let top = bounds.origin.y;
        let (thumb_top, thumb_h) = self.thumb;

        let hitbox = p.hitbox.clone();
        let drag = self.drag.clone();
        let on_press = self.on_press.clone();
        window.on_mouse_event(move |e: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || e.button != MouseButton::Left
                || !hitbox.is_hovered(window)
            {
                return;
            }
            let y = f32::from(e.position.y - top);
            drag.set(Some(y));
            window.refresh();
            on_press(y, y >= thumb_top && y < thumb_top + thumb_h, window, cx);
            cx.stop_propagation();
        });

        let drag = self.drag.clone();
        let on_drag = self.on_drag.clone();
        window.on_mouse_event(move |e: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble {
                return;
            }
            let Some(start) = drag.get() else { return };
            if e.pressed_button != Some(MouseButton::Left) {
                // Released outside the window.
                drag.set(None);
                window.refresh();
                return;
            }
            on_drag(f32::from(e.position.y - top) - start, window, cx);
        });

        let drag = self.drag.clone();
        window.on_mouse_event(move |e: &MouseUpEvent, phase, window, _| {
            if phase == DispatchPhase::Bubble
                && e.button == MouseButton::Left
                && drag.take().is_some()
            {
                window.refresh();
            }
        });
    }
}
