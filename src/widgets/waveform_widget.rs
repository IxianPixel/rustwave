//! Waveform seekbar.
//!
//! Rendering is split into two parts:
//!
//! 1. **Cached layers.** The bars are tessellated once per colour (played and
//!    unplayed) into a `canvas::Cache`. Each cache is rebuilt only when the
//!    peaks change (see `State::sync`, called from `Widget::diff`) or the widget
//!    is resized (the `Cache` handles that itself). On every frame the two cached
//!    layers are drawn clipped at the progress split, so no geometry is rebuilt.
//! 2. **Per-frame overlays.** These are things that change with the cursor or
//!    other fast-moving state, such as a hover preview or comment markers. They
//!    are drawn after the cached layers in `Waveform::draw_overlays` and never
//!    go into the caches.
//!
//! A custom `Widget` is used instead of a `canvas::Program` because cached
//! geometry carries baked-in clip bounds: a `Program` can't clip it at
//! `progress_x`, but a widget can, with `Renderer::with_layer`.

use std::sync::{Arc, LazyLock};

use crate::Message;
use iced::advanced::graphics::geometry::Renderer as _;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell};
use iced::widget::canvas::{self, Frame, Path};
use iced::{Color, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};

const PLAYED_COLOR: Color = Color::from_rgb(0.34, 0.59, 0.97); // Blue
const UNPLAYED_COLOR: Color = Color::from_rgb(0.4, 0.42, 0.49); // Grey
/// Fraction of the widget height used by a full-scale peak (leaves padding).
const BAR_HEIGHT_SCALE: f32 = 0.8;
const DEFAULT_HEIGHT: f32 = 100.0;

/// Placeholder shape shown before a track's real peaks are available. It is
/// built once and shared, so the fallback path doesn't allocate per view.
static FALLBACK_PEAKS: LazyLock<Arc<[f32]>> = LazyLock::new(|| {
    (0..200)
        .map(|i| ((i as f32 / 10.0).sin().abs() + 0.2).min(1.0))
        .collect()
});

/// Interactive waveform seekbar. Emits `Message::SeekToPosition` (0-100) on
/// click.
///
/// Build it with [`get_waveform_widget`] and chain builder methods to configure
/// it further.
pub struct Waveform {
    peaks: Arc<[f32]>,
    /// Playback progress, 0.0 to 1.0.
    progress: f32,
    height: Length,
}

/// Persistent widget state, kept in the widget tree across view rebuilds.
struct State {
    /// The peaks the caches were built from. Compared by pointer, so a new
    /// track invalidates the caches but re-rendering the same track doesn't.
    peaks: Arc<[f32]>,
    played: canvas::Cache,
    unplayed: canvas::Cache,
}

impl State {
    fn new(peaks: &Arc<[f32]>) -> Self {
        Self {
            peaks: Arc::clone(peaks),
            played: canvas::Cache::new(),
            unplayed: canvas::Cache::new(),
        }
    }

    /// Clear the cached layers if the peaks have changed.
    fn sync(&mut self, peaks: &Arc<[f32]>) {
        if !Arc::ptr_eq(&self.peaks, peaks) {
            self.peaks = Arc::clone(peaks);
            self.played.clear();
            self.unplayed.clear();
        }
    }
}

impl Waveform {
    fn new(peaks: Option<Arc<[f32]>>, progress: f32) -> Self {
        Self {
            peaks: peaks.unwrap_or_else(|| Arc::clone(&FALLBACK_PEAKS)),
            progress: progress.clamp(0.0, 1.0),
            height: Length::Fixed(DEFAULT_HEIGHT),
        }
    }

    /// Sets the height of the waveform.
    #[allow(dead_code)]
    pub fn height(mut self, height: impl Into<Length>) -> Self {
        self.height = height.into();
        self
    }

    /// Width of a single bar for a widget of the given width.
    fn bar_width(&self, width: f32) -> f32 {
        width / self.peaks.len().max(1) as f32
    }

    /// The x offset (local to the widget) where played turns into unplayed.
    /// It is snapped to a bar boundary so whole bars are coloured, matching
    /// the original per-bar rendering: bar `i` counts as played when its left
    /// edge is before `progress_x`.
    fn split_x(&self, width: f32) -> f32 {
        let bar_width = self.bar_width(width);
        if bar_width <= 0.0 {
            return 0.0;
        }
        let progress_x = width * self.progress;
        let played_bars = (progress_x / bar_width).ceil().min(self.peaks.len() as f32);
        (played_bars * bar_width).min(width)
    }

    /// Fill all bars as a single path in one colour. Called only when a
    /// cache is (re)built.
    fn fill_bars(&self, frame: &mut Frame, color: Color) {
        if self.peaks.is_empty() {
            return;
        }
        let Size { width, height } = frame.size();
        let bar_width = self.bar_width(width);
        let drawn_width = bar_width.max(1.0);

        let path = Path::new(|builder| {
            for (i, &peak) in self.peaks.iter().enumerate() {
                let bar_height = peak * height * BAR_HEIGHT_SCALE;
                let y = (height - bar_height) / 2.0;
                builder.rectangle(
                    Point::new(i as f32 * bar_width, y),
                    Size::new(drawn_width, bar_height),
                );
            }
        });
        frame.fill(&path, color);
    }

    /// Per-frame overlays drawn on top of the cached layers (hover preview,
    /// comment markers, ...). This runs on every redraw, so keep it cheap. Do
    /// not put anything here that could be cached instead. `bounds` is the
    /// widget's absolute layout bounds.
    ///
    /// To draw: build a `Frame::new(renderer, bounds.size())`, draw into it in
    /// local coordinates, then call
    /// `renderer.with_translation(Vector::new(bounds.x, bounds.y), |r| r.draw_geometry(frame.into_geometry()))`.
    fn draw_overlays(
        &self,
        _state: &State,
        _renderer: &mut Renderer,
        _bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) {
        // No overlays yet.
    }
}

impl Widget<Message, Theme, Renderer> for Waveform {
    fn size(&self) -> Size<Length> {
        Size::new(Length::Fill, self.height)
    }

    fn layout(
        &mut self,
        _tree: &mut Tree,
        _renderer: &Renderer,
        limits: &layout::Limits,
    ) -> layout::Node {
        layout::atomic(limits, Length::Fill, self.height)
    }

    fn tag(&self) -> tree::Tag {
        tree::Tag::of::<State>()
    }

    fn state(&self) -> tree::State {
        tree::State::new(State::new(&self.peaks))
    }

    fn diff(&self, tree: &mut Tree) {
        tree.state.downcast_mut::<State>().sync(&self.peaks);
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        _theme: &Theme,
        _style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if bounds.width < 1.0 || bounds.height < 1.0 {
            return;
        }
        let state = tree.state.downcast_ref::<State>();
        let size = bounds.size();
        let origin = Vector::new(bounds.x, bounds.y);
        let split = self.split_x(bounds.width);

        // --- 1. Cached layers, each clipped to its side of the split ---
        if split > 0.0 {
            let played = state
                .played
                .draw(renderer, size, |frame| self.fill_bars(frame, PLAYED_COLOR));
            let clip = Rectangle {
                width: split,
                ..bounds
            };
            renderer.with_layer(clip, |renderer| {
                renderer.with_translation(origin, |renderer| renderer.draw_geometry(played));
            });
        }
        if split < bounds.width {
            let unplayed = state.unplayed.draw(renderer, size, |frame| {
                self.fill_bars(frame, UNPLAYED_COLOR)
            });
            let clip = Rectangle {
                x: bounds.x + split,
                width: bounds.width - split,
                ..bounds
            };
            renderer.with_layer(clip, |renderer| {
                renderer.with_translation(origin, |renderer| renderer.draw_geometry(unplayed));
            });
        }

        // --- 2. Per-frame overlays (never cached) ---
        self.draw_overlays(state, renderer, bounds, cursor);
    }

    fn update(
        &mut self,
        _tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        if let Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) = event
            && let Some(position) = cursor.position_in(bounds)
        {
            let percent = (position.x / bounds.width * 100.0).clamp(0.0, 100.0);
            shell.publish(Message::SeekToPosition(percent));
            shell.capture_event();
        }
    }

    fn mouse_interaction(
        &self,
        _tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _viewport: &Rectangle,
        _renderer: &Renderer,
    ) -> mouse::Interaction {
        if cursor.is_over(layout.bounds()) {
            mouse::Interaction::Pointer
        } else {
            mouse::Interaction::default()
        }
    }
}

impl<'a> From<Waveform> for Element<'a, Message> {
    fn from(waveform: Waveform) -> Self {
        Element::new(waveform)
    }
}

/// Creates an interactive waveform seekbar that shows track progress and
/// allows seeking.
///
/// # Arguments
/// * `waveform_peaks` - Peak data (shared, so cloning it per view is just a
///   pointer copy). `None` shows a placeholder shape.
/// * `progress` - Current playback progress (0.0 to 1.0)
///
/// Returns a [`Waveform`], which converts into an `Element`. Chain builder
/// methods on it for further options.
pub fn get_waveform_widget(waveform_peaks: Option<Arc<[f32]>>, progress: f32) -> Waveform {
    Waveform::new(waveform_peaks, progress)
}
