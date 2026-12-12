//! Quick Look's zoom: an image fits the stage until the wheel zooms it or a click shows it at
//! actual size; everything else zooms in steps with Ctrl+wheel or Ctrl+= and Ctrl+-.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Bounds, Context, Pixels, Point, RenderImage, Window, point, px};

use super::super::{AppEvent, spawn_thread};
use super::pane::PreviewPane;
use super::quick_look::{look_stage, pdf_pad, pdf_pad_bottom};
use super::{IMAGE_SIDE, PageTurn, Preview, PreviewBody};

/// Quick Look zoom: fit to window by default; the wheel zooms around the pointer, a click toggles
/// actual size (one image pixel per screen pixel), and a drag pans. Everything else (text,
/// documents, listings, PDF pages) zooms in steps with Ctrl+wheel, kept from item to item until
/// Quick Look closes.
pub(super) struct Zoom {
    /// Step in [`DOC_ZOOMS`] for everything but images
    pub(super) doc: usize,
    /// Wheel notches not yet turned into a document zoom step or a page turn (touchpads send
    /// fractions)
    pub(super) wheel: f32,
    pub(super) on: bool,
    /// Displayed size relative to actual size (1.0 = 100%) while `on`.
    pub(super) scale: f32,
    /// Full-resolution image (long side up to [`ZOOM_SIDE`]); until loaded, the preview image is
    /// scaled up
    pub(super) full: Option<Arc<RenderImage>>,
    /// Long side of `full`, or zero if it is not loaded.
    pub(super) full_side: u32,
    /// Resolution currently being loaded, or zero when idle.
    pub(super) requested_side: u32,
    pub(super) generation: u64,
    /// Image top-left relative to the image area's top-left
    pub(super) pan: Point<Pixels>,
    /// Press position and last position; releasing without much movement counts as a click
    pub(super) press: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Image area bounds, known after paint
    pub(super) view: Rc<Cell<Bounds<Pixels>>>,
}

impl Default for Zoom {
    fn default() -> Self {
        Self {
            doc: DOC_ZOOM_NORMAL,
            wheel: 0.,
            on: false,
            scale: 0.,
            full: None,
            full_side: 0,
            requested_side: 0,
            generation: 0,
            pan: Point::default(),
            press: None,
            view: Rc::default(),
        }
    }
}

/// Quick Look's document zoom steps (text size, or PDF page size relative to fitting the stage).
pub(super) const DOC_ZOOMS: [f32; 10] = [0.75, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3.];
pub(super) const DOC_ZOOM_NORMAL: usize = 2;
/// Longest side (device pixels) a zoomed PDF page is rendered at; past it the page is scaled up
/// (a full-screen page at 300 % would otherwise be a 100 MB bitmap).
pub(super) const PDF_ZOOM_SIDE: f32 = 4096.;

/// Long side of the high-res image for "actual size" (8192² × 4 ≈ 256 MB).
/// The photo decoder has a 512 MiB allocation limit.
pub(super) const ZOOM_SIDE: u32 = 8192;
const ZOOM_RENDER_DELAY: Duration = Duration::from_millis(120);
/// Zoom change per wheel notch
pub(super) const ZOOM_STEP: f32 = 1.2;
/// Largest zoom (relative to actual size)
pub(super) const ZOOM_MAX: f32 = 16.;

/// Long side needed to keep the image sharp at this zoom. The preview already has up to
/// `IMAGE_SIDE` pixels, so no additional decode is needed until zooming requires more.
fn zoom_render_side(width: u32, height: u32, zoom: f32) -> Option<u32> {
    let native_side = width.max(height).min(ZOOM_SIDE);
    let needed = (native_side as f64 * f64::from(zoom)).ceil() as u32;
    let side = needed.min(native_side);
    (side > IMAGE_SIDE).then_some(side)
}

/// Fit-to-window rect of the image within the image area (centered, aspect kept).
pub(super) fn fit_rect(view: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    let aspect = width as f32 / height.max(1) as f32;
    let (vw, vh) = (view.size.width, view.size.height);
    let fw = vw.min(vh * aspect);
    let fh = fw / aspect;
    Bounds::new(
        point(
            view.origin.x + (vw - fw) / 2.,
            view.origin.y + (vh - fh) / 2.,
        ),
        gpui::size(fw, fh),
    )
}

/// Image size at 100% (logical pixels).
pub(super) fn actual_size(width: u32, height: u32, scale: f32) -> gpui::Size<Pixels> {
    gpui::size(px(width as f32 / scale), px(height as f32 / scale))
}

/// Where Quick Look draws the image when not zoomed: fitted to the area, but never enlarged past
/// its actual size (`scale` is the window's scale factor). A small image stays sharp at 1:1 in
/// the middle instead of being blown up into a blur; the wheel still zooms past that.
pub(super) fn shown_rect(
    view: Bounds<Pixels>,
    width: u32,
    height: u32,
    scale: f32,
) -> Bounds<Pixels> {
    let fit = fit_rect(view, width, height);
    let actual = actual_size(width, height, scale);
    if fit.size.width <= actual.width {
        return fit;
    }
    Bounds::new(
        point(
            view.origin.x + (view.size.width - actual.width) / 2.,
            view.origin.y + (view.size.height - actual.height) / 2.,
        ),
        actual,
    )
}

/// An image larger than the area can't be dragged past its edges; a smaller one stays centered.
pub(super) fn clamp_pan(
    pan: Point<Pixels>,
    content: gpui::Size<Pixels>,
    view: gpui::Size<Pixels>,
) -> Point<Pixels> {
    let axis = |p: Pixels, c: Pixels, v: Pixels| {
        if c > v {
            p.max(v - c).min(px(0.))
        } else {
            (v - c) / 2.
        }
    };
    point(
        axis(pan.x, content.width, view.width),
        axis(pan.y, content.height, view.height),
    )
}

impl PreviewPane {
    /// Back to fit-to-window, dropping the high-res image.
    pub(in crate::explorer) fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.previewer.zoom.full.take() {
            crate::media::drop_image_later(image, cx);
        }
        self.previewer.zoom.on = false;
        self.previewer.zoom.press = None;
        self.previewer.zoom.full_side = 0;
        self.previewer.zoom.requested_side = 0;
        self.previewer.zoom.generation += 1;
    }

    pub(in crate::explorer) fn handle_zoom_image(
        &mut self,
        generation: u64,
        side: u32,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.previewer.zoom.generation
            || !self.previewer.zoom.on
            || self.previewer.zoom.requested_side != side
        {
            if let Some(image) = image {
                crate::media::drop_image_later(image, cx);
            }
            return;
        }
        self.previewer.zoom.requested_side = 0;
        match image {
            Some(image) => {
                if let Some(old) = self.previewer.zoom.full.replace(image) {
                    crate::media::drop_image_later(old, cx);
                }
                self.previewer.zoom.full_side = side;
                cx.notify();
            }
            None => log::debug!("could not render Quick Look image at {side}px"),
        }
    }

    /// Click toggles fit and actual size. When zooming in, the clicked point stays centered.
    pub(super) fn toggle_zoom(&mut self, at: Point<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let Some(Preview {
            path,
            body: PreviewBody::Image { width, height, .. },
            ..
        }) = &self.preview
        else {
            return;
        };
        let (width, height, path) = (*width, *height, path.clone());
        if self.previewer.zoom.on {
            self.previewer.zoom.on = false;
            self.release_zoom_image(cx);
            cx.notify();
            return;
        }
        let view = self.previewer.zoom.view.get();
        let fit = shown_rect(view, width, height, scale);
        let fx = ((at.x - fit.origin.x) / fit.size.width).clamp(0., 1.);
        let fy = ((at.y - fit.origin.y) / fit.size.height).clamp(0., 1.);
        let content = actual_size(width, height, scale);
        let pan = point(
            view.size.width / 2. - content.width * fx,
            view.size.height / 2. - content.height * fy,
        );
        self.previewer.zoom.pan = clamp_pan(pan, content, view.size);
        self.previewer.zoom.on = true;
        self.previewer.zoom.scale = 1.;
        self.load_full_image(path, width, height, cx);
        cx.notify();
    }

    /// Wheel over the image: zoom in or out by `notches` (positive = in), keeping the image point
    /// under the pointer `at` in place. Zooming out past fit-to-window goes back to fit.
    pub(super) fn wheel_zoom(
        &mut self,
        at: Point<Pixels>,
        notches: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        let Some(Preview {
            path,
            body: PreviewBody::Image { width, height, .. },
            ..
        }) = &self.preview
        else {
            return;
        };
        let (width, height, path) = (*width, *height, path.clone());
        let view = self.previewer.zoom.view.get();
        if view.size.width <= px(0.) || notches == 0. {
            return;
        }
        let actual = actual_size(width, height, scale);
        // Everything below is relative to the image area's top-left.
        let fit = shown_rect(
            Bounds::new(Point::default(), view.size),
            width,
            height,
            scale,
        );
        let fit_scale = fit.size.width / actual.width;
        let (current, pan) = if self.previewer.zoom.on {
            (self.previewer.zoom.scale, self.previewer.zoom.pan)
        } else {
            (fit_scale, fit.origin)
        };
        let next = (current * ZOOM_STEP.powf(notches)).min(ZOOM_MAX);
        if next <= fit_scale {
            self.previewer.zoom.on = false;
            self.release_zoom_image(cx);
            cx.notify();
            return;
        }
        let pointer = at - view.origin;
        let shown = gpui::size(actual.width * current, actual.height * current);
        let fx = (pointer.x - pan.x) / shown.width;
        let fy = (pointer.y - pan.y) / shown.height;
        let content = gpui::size(actual.width * next, actual.height * next);
        let pan = point(
            pointer.x - content.width * fx,
            pointer.y - content.height * fy,
        );
        self.previewer.zoom.pan = clamp_pan(pan, content, view.size);
        self.previewer.zoom.scale = next;
        self.previewer.zoom.on = true;
        self.load_full_image(path, width, height, cx);
        cx.notify();
    }

    /// Release any sharper decode and invalidate its outstanding render request.
    fn release_zoom_image(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.previewer.zoom.full.take() {
            crate::media::drop_image_later(image, cx);
        }
        self.previewer.zoom.full_side = 0;
        self.previewer.zoom.requested_side = 0;
        self.previewer.zoom.generation += 1;
    }

    /// Decode to the resolution required by the current zoom, debouncing wheel events so a burst
    /// does not start a separate decode for every notch.
    pub(super) fn load_full_image(
        &mut self,
        path: PathBuf,
        width: u32,
        height: u32,
        cx: &mut Context<Self>,
    ) {
        let Some(side) = zoom_render_side(width, height, self.previewer.zoom.scale) else {
            self.release_zoom_image(cx);
            return;
        };
        if self.previewer.zoom.full_side == side {
            if self.previewer.zoom.requested_side != 0 {
                self.previewer.zoom.generation += 1;
                self.previewer.zoom.requested_side = 0;
            }
            return;
        }
        if self.previewer.zoom.requested_side == side {
            return;
        }

        self.previewer.zoom.generation += 1;
        let generation = self.previewer.zoom.generation;
        self.previewer.zoom.requested_side = side;
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ZOOM_RENDER_DELAY).await;
            let current = this
                .read_with(cx, |this, _| {
                    let zoom = &this.previewer.zoom;
                    zoom.on && zoom.generation == generation && zoom.requested_side == side
                })
                .unwrap_or(false);
            if !current {
                return;
            }
            spawn_thread("zoom-image", move || {
                // A camera raw file shows the preview it carries (#333).
                let raw = path
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| arke_core::raw::is_raw_extension(&ext.to_ascii_lowercase()));
                let photo = if raw {
                    arke_core::thumbs::raw_photo(fs.as_ref(), &path, side)
                } else {
                    fs.read(&path, arke_core::filetype::MAX_THUMBNAIL_SOURCE)
                        .ok()
                        .and_then(|bytes| arke_core::thumbs::decode_photo(&bytes, side).ok())
                };
                let image = photo.and_then(|photo| crate::media::to_render_image(photo.image));
                let _ = tx.send(AppEvent::ZoomImage {
                    generation,
                    side,
                    image,
                });
            });
        })
        .detach();
    }

    /// Displayed image size while zoomed.
    pub(super) fn zoomed_size(&self, width: u32, height: u32, scale: f32) -> gpui::Size<Pixels> {
        let actual = actual_size(width, height, scale);
        gpui::size(
            actual.width * self.previewer.zoom.scale,
            actual.height * self.previewer.zoom.scale,
        )
    }

    pub(super) fn pan_zoom(&mut self, delta: Point<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let Some(PreviewBody::Image { width, height, .. }) = self.preview.as_ref().map(|p| &p.body)
        else {
            return;
        };
        let content = self.zoomed_size(*width, *height, scale);
        self.previewer.zoom.pan = clamp_pan(
            self.previewer.zoom.pan + delta,
            content,
            self.previewer.zoom.view.get().size,
        );
        cx.notify();
    }

    /// Quick Look's image area: the stage between the title and bottom bars. Computed from the
    /// window rather than measured, so the first frame and the PDF render size already match.
    pub(super) fn look_area(&self) -> gpui::Size<Pixels> {
        look_stage(self.props.screen.0)
    }

    /// Box a PDF page fits in on the stage (inside the room around it).
    pub(super) fn look_page_area(&self) -> gpui::Size<Pixels> {
        let stage = self.look_area();
        gpui::size(
            (stage.width - pdf_pad() * 2.).max(px(1.)),
            (stage.height - pdf_pad() - pdf_pad_bottom()).max(px(1.)),
        )
    }

    /// Box a PDF page is drawn in at the document zoom: the page area scaled.
    pub(super) fn look_pdf_area(&self) -> gpui::Size<Pixels> {
        let area = self.look_page_area();
        let zoom = self.doc_zoom();
        gpui::size(area.width * zoom, area.height * zoom)
    }

    /// Box a Quick Look PDF page is rendered for (logical pixels): the zoomed page area, no
    /// larger than [`PDF_ZOOM_SIDE`] device pixels on its long side (`scale` is the window's).
    pub(super) fn look_pdf_box(&self, scale: f32) -> gpui::Size<Pixels> {
        let area = self.look_pdf_area();
        let long = f32::from(area.width.max(area.height)) * scale;
        let shrink = (PDF_ZOOM_SIDE / long.max(1.)).min(1.);
        gpui::size(area.width * shrink, area.height * shrink)
    }

    /// Quick Look's document zoom (1.0 = normal).
    pub(crate) fn doc_zoom(&self) -> f32 {
        DOC_ZOOMS[self.previewer.zoom.doc.min(DOC_ZOOMS.len() - 1)]
    }

    /// Ctrl+wheel in Quick Look: `notches` (positive = in) zoom an image around `at`, or step the
    /// document zoom once per whole notch.
    pub(super) fn look_zoom_wheel(
        &mut self,
        at: Point<Pixels>,
        notches: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        ) {
            self.wheel_zoom(at, notches, scale, cx);
            return;
        }
        self.previewer.zoom.wheel += notches;
        let whole = self.previewer.zoom.wheel.trunc();
        if whole != 0. {
            self.previewer.zoom.wheel -= whole;
            // A wheel never sends anywhere near i32's range; the steps are clamped anyway.
            self.step_doc_zoom(whole.clamp(-16., 16.) as i32, cx);
        }
    }

    /// Moves the document zoom `steps` steps (clamped to [`DOC_ZOOMS`]).
    pub(super) fn step_doc_zoom(&mut self, steps: i32, cx: &mut Context<Self>) {
        let last = DOC_ZOOMS.len() - 1;
        let next = self
            .previewer
            .zoom
            .doc
            .saturating_add_signed(steps as isize)
            .min(last);
        if next != self.previewer.zoom.doc {
            self.previewer.zoom.doc = next;
            cx.notify();
        }
    }

    /// Ctrl+= / Ctrl+- (`Some(±1)`) and Ctrl+0 (`None`) while Quick Look is open; otherwise the
    /// keys pass on.
    pub(in crate::explorer) fn look_zoom_key(
        &mut self,
        steps: Option<i32>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.props.look_open {
            cx.propagate();
            return;
        }
        let image = matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        );
        match steps {
            Some(steps) if image => {
                let center = self.previewer.zoom.view.get().center();
                self.wheel_zoom(center, steps as f32, window.scale_factor(), cx);
            }
            Some(steps) => self.step_doc_zoom(steps, cx),
            None if image => {
                self.previewer.zoom.on = false;
                self.release_zoom_image(cx);
                cx.notify();
            }
            None => self.reset_doc_zoom(cx),
        }
    }

    /// Document zoom back to 100%.
    pub(super) fn reset_doc_zoom(&mut self, cx: &mut Context<Self>) {
        if self.previewer.zoom.doc != DOC_ZOOM_NORMAL {
            self.previewer.zoom.doc = DOC_ZOOM_NORMAL;
            cx.notify();
        }
    }

    /// Plain wheel over a PDF or slides in Quick Look: scrolls the page while it can (zoomed in),
    /// then turns to the next or previous one, landing on its top or bottom so reading flows on.
    /// Returns whether the wheel was used for a page turn.
    pub(super) fn look_wheel_pages(
        &mut self,
        delta: Point<Pixels>,
        cx: &mut Context<Self>,
    ) -> bool {
        let (pages, scrolls) = match self.preview.as_ref().map(|p| &p.body) {
            // The fitted page isn't in a scroll view; only a zoomed one is.
            Some(PreviewBody::Pdf(view)) => (view.render.pages, self.doc_zoom() > 1.),
            Some(PreviewBody::Slides(view)) => (
                u32::try_from(view.deck.slides.len()).unwrap_or(u32::MAX),
                true,
            ),
            _ => return false,
        };
        if pages < 2 || delta.y == px(0.) {
            return false;
        }
        let down = delta.y < px(0.);
        if scrolls {
            let (offset, max) = (
                self.previewer.look_scroll.offset().y,
                self.previewer.look_scroll.max_offset().y,
            );
            let at_edge = if down {
                offset <= -max + px(0.5)
            } else {
                offset >= px(-0.5)
            };
            if !at_edge {
                self.previewer.zoom.wheel = 0.;
                return false;
            }
        }
        let line = crate::theme::scaled_px(20.);
        self.previewer.zoom.wheel += delta.y / (line * 3.);
        if self.previewer.zoom.wheel.abs() < 1. {
            return true;
        }
        self.previewer.zoom.wheel = 0.;
        let turn = if down { PageTurn::Next } else { PageTurn::Prev };
        let x = self.previewer.look_scroll.offset().x;
        let before = self.look_page();
        self.turn_pdf_page(turn, cx);
        // At the first or last page nothing turns and the page stays where it is.
        if self.look_page() != before {
            self.previewer.look_scroll.set_offset(point(x, px(0.)));
            if !down {
                // Going back lands at the page's end.
                self.previewer.look_scroll.scroll_to_bottom();
            }
        }
        true
    }

    /// The PDF page or slide Quick Look shows (or is about to).
    pub(super) fn look_page(&self) -> Option<usize> {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Pdf(view)) => {
                Some(view.pending.map_or(view.page, |(page, _)| page) as usize)
            }
            Some(PreviewBody::Slides(view)) => Some(view.page),
            _ => None,
        }
    }
}

#[cfg(test)]
mod zoom_tests {
    use super::super::quick_look::look_card;
    use super::*;
    use crate::theme;

    #[test]
    fn fit_and_clamp() {
        let view = Bounds::new(
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(20.)),
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(300.)),
        );
        // Wide image: fills the width with space above and below.
        let fit = fit_rect(view, 800, 200);
        assert_eq!(
            fit.size,
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(100.))
        );
        assert_eq!(
            fit.origin,
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(120.))
        );
        // Larger than the view: can't drag past the edges. Smaller: centered.
        let content = gpui::size(
            crate::theme::scaled_px(1000.),
            crate::theme::scaled_px(200.),
        );
        let p = clamp_pan(
            point(crate::theme::scaled_px(50.), px(-80.)),
            content,
            view.size,
        );
        assert_eq!(p, point(px(0.), crate::theme::scaled_px(50.)));
        let p = clamp_pan(point(px(-900.), px(0.)), content, view.size);
        assert_eq!(p.x, px(-600.));
    }

    /// Fit mode shrinks large images but leaves small ones at actual size, centered.
    #[test]
    fn small_images_are_not_enlarged() {
        let view = Bounds::new(
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(20.)),
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(300.)),
        );
        // 64 × 48 at 100 %: drawn 64 × 48 in the middle, not stretched to 400 × 300.
        let shown = shown_rect(view, 64, 48, 1.);
        assert_eq!(
            shown.size,
            gpui::size(crate::theme::scaled_px(64.), crate::theme::scaled_px(48.))
        );
        assert_eq!(shown.origin, point(px(10. + 168.), px(20. + 126.)));
        // At 200 % scaling its actual size is half that in logical pixels.
        assert_eq!(
            shown_rect(view, 64, 48, 2.).size,
            gpui::size(crate::theme::scaled_px(32.), crate::theme::scaled_px(24.))
        );
        // Larger than the view: same as fit.
        assert_eq!(shown_rect(view, 800, 200, 1.), fit_rect(view, 800, 200));
    }

    #[test]
    fn image_render_resolution_tracks_zoom_in_and_out() {
        assert_eq!(zoom_render_side(6000, 4000, 0.25), None);
        assert_eq!(zoom_render_side(6000, 4000, 0.5), Some(3000));
        assert_eq!(zoom_render_side(6000, 4000, 1.), Some(6000));
        assert_eq!(zoom_render_side(6000, 4000, 2.), Some(6000));
        assert_eq!(zoom_render_side(12000, 8000, 1.), Some(ZOOM_SIDE));
        assert_eq!(zoom_render_side(1200, 800, 4.), None);
    }

    /// Quick Look takes most of the window, keeps a margin on small windows and stops growing on
    /// big screens; the stage is what's left under the title bar and above the bottom bar.
    #[test]
    fn quick_look_card_follows_the_window() {
        let card = look_card(gpui::size(
            crate::theme::scaled_px(1280.),
            crate::theme::scaled_px(800.),
        ));
        assert!(
            card.width > crate::theme::scaled_px(1100.)
                && card.width <= crate::theme::scaled_px(1280.) - theme::ql_margin() * 2.
        );
        assert!(
            card.height > crate::theme::scaled_px(680.)
                && card.height <= crate::theme::scaled_px(800.) - theme::ql_margin() * 2.
        );
        let small = look_card(gpui::size(
            crate::theme::scaled_px(300.),
            crate::theme::scaled_px(300.),
        ));
        assert_eq!(
            small,
            gpui::size(crate::theme::scaled_px(252.), crate::theme::scaled_px(252.))
        );
        let huge = look_card(gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        ));
        assert_eq!(huge, gpui::size(theme::ql_max_w(), theme::ql_max_h()));
        let stage = look_stage(gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        ));
        assert_eq!(
            stage.height,
            theme::ql_max_h() - theme::h_bar() - theme::h_ctx() - px(2.)
        );
        // The stage takes the card's whole width.
        assert_eq!(stage.width, theme::ql_max_w());
        // A window too small for a card still gets a positive size.
        let tiny = look_stage(gpui::size(
            crate::theme::scaled_px(10.),
            crate::theme::scaled_px(10.),
        ));
        assert!(tiny.width > px(0.) && tiny.height > px(0.));
    }

    /// Dragging an edge of the centered card changes that side by twice the move (so the edge
    /// follows the pointer), within the smallest card and the window, and leaves the other side
    /// as it was.
    #[test]
    fn dragging_a_card_edge_sizes_one_side() {
        use super::super::quick_look::{LookEdge, dragged_look, look_card_sized};
        let window = gpui::size(
            crate::theme::scaled_px(1200.),
            crate::theme::scaled_px(800.),
        );
        let start = look_card_sized(window, (None, None));
        let by = |edge, dx: f32, dy: f32, user| {
            dragged_look(
                window,
                start,
                edge,
                point(crate::theme::scaled_px(dx), crate::theme::scaled_px(dy)),
                user,
            )
        };
        // The right edge 50 px in: 100 px narrower; the left edge in by 50 does the same.
        let (width, height) = by(LookEdge::Right, -50., 0., (None, None));
        assert_eq!(width, Some(start.width - crate::theme::scaled_px(100.)));
        assert_eq!(height, None, "the height stays automatic");
        assert_eq!(by(LookEdge::Left, 50., 0., (None, None)).0, width);
        // The bottom edge in by 40: the width the user had is kept.
        let kept = Some(crate::theme::scaled_px(700.));
        let (width, height) = by(LookEdge::Bottom, 0., -40., (kept, None));
        assert_eq!(width, kept);
        assert_eq!(height, Some(start.height - crate::theme::scaled_px(80.)));
        // Dragged far in, it stops at the smallest card; far out, at the window less its margin.
        let smallest = look_card_sized(window, (Some(px(1.)), Some(px(1.))));
        assert!(smallest.width >= crate::theme::scaled_px(360.));
        assert_eq!(
            by(LookEdge::Top, 0., 5000., (None, None)).1,
            Some(smallest.height)
        );
        let largest = look_card_sized(window, (Some(px(1e6)), Some(px(1e6))));
        assert_eq!(
            by(LookEdge::Right, 5000., 0., (None, None)).0,
            Some(largest.width)
        );
        assert!(largest.width < window.width && largest.height < window.height);
        // A size the user gave beats the automatic cap on a big screen, up to the window.
        let big = gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        );
        let wide = look_card_sized(big, (Some(theme::ql_max_w() + px(200.)), None));
        assert_eq!(wide.width, theme::ql_max_w() + px(200.));
        assert_eq!(wide.height, theme::ql_max_h());
    }
}
