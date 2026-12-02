//! Waveform seekbar.
//!
//! Rendering is split into two parts:
//!
//! 1. **Cached layers.** The bars are tessellated once per colour (played,
//!    unplayed and hover preview) into a `canvas::Cache`. Each cache is
//!    rebuilt only when the peaks change (see `State::sync`, called from
//!    `Widget::diff`) or the widget is resized (the `Cache` handles that
//!    itself). On every frame the cached layers are drawn clipped (played and
//!    unplayed at the progress split, preview to the span between the split
//!    and the cursor), so no geometry is rebuilt. Never tessellate the bars
//!    per frame: lyon takes tens of ms (release) to fill ~1800 adjacent bars.
//! 2. **Per-frame overlays.** These are things that change with the cursor or
//!    other fast-moving state, such as the hover cursor line, time label or
//!    comment tooltip. They are drawn after the cached layers in
//!    `Waveform::draw_overlays` and never go into the caches. They must be
//!    drawn inside their own
//!    `Renderer::with_layer`: iced composites child layers above the base
//!    layer, so anything drawn straight into the base layer would end up
//!    *behind* the clipped cached layers.
//!
//! A custom `Widget` is used instead of a `canvas::Program` because cached
//! geometry carries baked-in clip bounds: a `Program` can't clip it at
//! `progress_x`, but a widget can, with `Renderer::with_layer`.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use crate::Message;
use crate::models::SoundCloudComment;
use crate::utilities::DurationFormat;
use iced::advanced::graphics::geometry::Renderer as _;
use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer::{self, Renderer as _};
use iced::advanced::widget::{Tree, Widget, tree};
use iced::advanced::{Clipboard, Shell};
use iced::alignment::Vertical;
use iced::widget::canvas::{self, Frame, Path, Stroke, Text};
use iced::widget::text::{Alignment, Shaping};
use iced::{Color, Element, Event, Length, Point, Rectangle, Renderer, Size, Theme, Vector, mouse};

const PLAYED_COLOR: Color = Color::from_rgb(0.34, 0.59, 0.97); // Blue
const UNPLAYED_COLOR: Color = Color::from_rgb(0.4, 0.42, 0.49); // Grey
/// Fraction of the widget height used by a full-scale peak (leaves padding).
const BAR_HEIGHT_SCALE: f32 = 0.8;
const DEFAULT_HEIGHT: f32 = 100.0;

/// Lighter blue used for the hover preview between progress and cursor.
const PREVIEW_COLOR: Color = Color::from_rgb(0.62, 0.77, 1.0);
const CURSOR_LINE_COLOR: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.6);
const TOOLTIP_BG: Color = Color::from_rgba(0.09, 0.09, 0.13, 0.9);
const TOOLTIP_FG: Color = Color::from_rgb(0.92, 0.93, 0.96);
const TOOLTIP_WIDTH: f32 = 46.0;
const TOOLTIP_HEIGHT: f32 = 18.0;
const TOOLTIP_TEXT_SIZE: f32 = 12.0;

/// Comment markers sit in the strip below the bars (bars use 80% of height).
const MARKER_SIZE: f32 = 3.0;
const MARKER_BOTTOM_INSET: f32 = 2.0;
const MARKER_COLOR: Color = Color::from_rgba(0.80, 0.84, 0.96, 0.55);
const MARKER_HOVER_COLOR: Color = Color::from_rgb(0.98, 0.70, 0.53);
/// How long each auto-shown (live) comment stays up. Comments posted while
/// one is up don't queue: when it expires, the newest of them takes over (see
/// [`build_live_schedule`]).
const LIVE_COMMENT_WINDOW: Duration = Duration::from_secs(2);
/// Minimum gap between the hover mm:ss label and a comment box below it.
const COMMENT_LABEL_GAP: f32 = 4.0;
/// Horizontal distance (px) from a marker within which it counts as hovered.
const COMMENT_HIT_RADIUS_PX: f32 = 4.0;
const COMMENT_TEXT_SIZE: f32 = 13.0;
/// Top edge of the hover mm:ss label.
const LABEL_TOP: f32 = 2.0;
const COMMENT_PADDING: f32 = 6.0;
const COMMENT_MAX_WIDTH: f32 = 420.0;
/// Rough average glyph width as a fraction of font size, used to size the
/// comment tooltip without a text-measurement pass.
const GLYPH_WIDTH_FACTOR: f32 = 0.55;

/// Shared empty comment list, so a waveform without comments doesn't allocate.
static NO_COMMENTS: LazyLock<Arc<[SoundCloudComment]>> = LazyLock::new(|| Arc::from([]));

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
    /// Track duration, used to label the hover position as mm:ss and to
    /// place comment markers.
    duration: Duration,
    /// Timed comments, sorted by timestamp. Empty hides markers.
    comments: Arc<[SoundCloudComment]>,
    height: Length,
}

/// Persistent widget state, kept in the widget tree across view rebuilds.
struct State {
    /// The peaks the caches were built from. Compared by pointer, so a new
    /// track invalidates the caches but re-rendering the same track doesn't.
    peaks: Arc<[f32]>,
    played: canvas::Cache,
    unplayed: canvas::Cache,
    /// All bars in the hover preview colour, clipped per frame to the span
    /// between the split and the cursor. Tessellating just that span every
    /// mouse move cost tens of ms (lyon is slow on many adjacent rects).
    preview: canvas::Cache,
    /// The comments and duration the marker cache was built from. Comments
    /// are compared by pointer, like the peaks.
    comments: Arc<[SoundCloudComment]>,
    marker_duration: Duration,
    markers: canvas::Cache,
    /// When each live comment shows, built from `comments` alongside the
    /// marker cache. Sorted by start.
    live_schedule: Vec<LiveSlot>,
    /// Cursor x (local to the widget) while hovering. Drives the per-frame
    /// hover overlay only; it never touches the caches.
    hover_x: Option<f32>,
}

impl State {
    fn new(waveform: &Waveform) -> Self {
        Self {
            peaks: Arc::clone(&waveform.peaks),
            played: canvas::Cache::new(),
            unplayed: canvas::Cache::new(),
            preview: canvas::Cache::new(),
            comments: Arc::clone(&waveform.comments),
            marker_duration: waveform.duration,
            markers: canvas::Cache::new(),
            live_schedule: live_schedule(&waveform.comments),
            hover_x: None,
        }
    }

    /// Clear the cached layers whose inputs have changed.
    fn sync(&mut self, waveform: &Waveform) {
        if !Arc::ptr_eq(&self.peaks, &waveform.peaks) {
            self.peaks = Arc::clone(&waveform.peaks);
            self.played.clear();
            self.unplayed.clear();
            self.preview.clear();
        }
        if !Arc::ptr_eq(&self.comments, &waveform.comments)
            || self.marker_duration != waveform.duration
        {
            self.comments = Arc::clone(&waveform.comments);
            self.marker_duration = waveform.duration;
            self.markers.clear();
            self.live_schedule = live_schedule(&self.comments);
        }
    }
}

impl Waveform {
    fn new(peaks: Option<Arc<[f32]>>, progress: f32, duration: Duration) -> Self {
        Self {
            peaks: peaks.unwrap_or_else(|| Arc::clone(&FALLBACK_PEAKS)),
            progress: progress.clamp(0.0, 1.0),
            duration,
            comments: Arc::clone(&NO_COMMENTS),
            height: Length::Fixed(DEFAULT_HEIGHT),
        }
    }

    /// Shows timed comments as markers, with a tooltip on hover. `comments`
    /// must be sorted by timestamp.
    pub fn comments(mut self, comments: Arc<[SoundCloudComment]>) -> Self {
        self.comments = comments;
        self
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

    /// The x range (local) of the hover preview: whole bars whose left edge
    /// lies between the progress split and the cursor, using the same
    /// left-edge rule as the played/unplayed layers. `None` if no bar is in it.
    fn preview_span(&self, width: f32, hover_x: f32) -> Option<(f32, f32)> {
        preview_span(
            self.split_x(width),
            hover_x.clamp(0.0, width),
            self.bar_width(width),
            self.peaks.len(),
        )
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
    /// local coordinates (text included), then draw the geometry inside a new
    /// layer opened after the cached ones:
    /// `renderer.with_layer(bounds, |r| r.with_translation(origin, |r| r.draw_geometry(geometry)))`.
    /// Without that layer, the overlay lands in the base layer and renders
    /// behind the cached waveform layers.
    fn draw_overlays(
        &self,
        state: &State,
        renderer: &mut Renderer,
        bounds: Rectangle,
        _cursor: mouse::Cursor,
    ) {
        let hover_x = state.hover_x;
        let hovered = hover_x.and_then(|x| self.comment_at(x, bounds.width));
        // A hovered comment takes precedence over the live one
        let live = hovered
            .is_none()
            .then(|| self.live_comment(state))
            .flatten();
        if hover_x.is_none() && live.is_none() {
            return;
        }

        let mut frame = Frame::new(renderer, bounds.size());
        if let Some(x) = hover_x {
            self.draw_hover_overlay(&mut frame, x);
        }
        // The mm:ss label sits at the top; comment boxes are centred below it
        if let Some(comment) = hovered.or(live) {
            self.draw_comment_tooltip(&mut frame, comment);
        }
        let geometry = frame.into_geometry();
        // Own layer, opened after the cached layers, so it composites on top
        // of them (the base layer renders beneath all child layers).
        renderer.with_layer(bounds, |renderer| {
            renderer.with_translation(Vector::new(bounds.x, bounds.y), |renderer| {
                renderer.draw_geometry(geometry)
            });
        });
    }

    /// Hover cursor line and mm:ss time label. Drawn in local coordinates.
    /// The lighter preview bars come from the cached `preview` layer instead
    /// (see [`Waveform::preview_span`]).
    fn draw_hover_overlay(&self, frame: &mut Frame, hover_x: f32) {
        let Size { width, height } = frame.size();
        let hover_x = hover_x.clamp(0.0, width);

        // Cursor line.
        frame.stroke(
            &Path::line(Point::new(hover_x, 0.0), Point::new(hover_x, height)),
            Stroke::default()
                .with_width(1.0)
                .with_color(CURSOR_LINE_COLOR),
        );

        // Time label, clamped so it stays inside the widget. Skipped while
        // the duration is unknown (stream still loading).
        if self.duration.is_zero() || width <= 0.0 {
            return;
        }
        let hover_time = self.duration.mul_f32(hover_x / width);
        let half = TOOLTIP_WIDTH / 2.0;
        let center_x = if width > TOOLTIP_WIDTH {
            hover_x.clamp(half, width - half)
        } else {
            width / 2.0
        };
        let top = LABEL_TOP;
        frame.fill(
            &Path::rounded_rectangle(
                Point::new(center_x - half, top),
                Size::new(TOOLTIP_WIDTH, TOOLTIP_HEIGHT),
                4.0.into(),
            ),
            TOOLTIP_BG,
        );
        frame.fill_text(Text {
            content: hover_time.format_as_mmss(),
            position: Point::new(center_x, top + TOOLTIP_HEIGHT / 2.0),
            color: TOOLTIP_FG,
            size: TOOLTIP_TEXT_SIZE.into(),
            align_x: Alignment::Center,
            align_y: Vertical::Center,
            ..Text::default()
        });
    }
}

impl Waveform {
    /// X offset (local) of a comment timestamp, or `None` while the duration
    /// is unknown.
    fn comment_x(&self, timestamp_ms: u64, width: f32) -> Option<f32> {
        let duration_ms = self.duration.as_millis() as f32;
        (duration_ms > 0.0).then(|| (timestamp_ms as f32 / duration_ms).clamp(0.0, 1.0) * width)
    }

    /// The comment whose marker is within `COMMENT_HIT_RADIUS_PX` of `x`.
    fn comment_at(&self, x: f32, width: f32) -> Option<&SoundCloudComment> {
        let duration_ms = self.duration.as_millis() as f32;
        if self.comments.is_empty() || duration_ms <= 0.0 || width <= 0.0 {
            return None;
        }
        let ms_per_px = duration_ms / width;
        let target = (x.clamp(0.0, width) * ms_per_px) as u64;
        let tolerance = (COMMENT_HIT_RADIUS_PX * ms_per_px) as u64;
        comment_near(&self.comments, target, tolerance).map(|i| &self.comments[i])
    }

    /// The comment scheduled at the current playback position (see
    /// [`live_schedule`]). A pure function of the position, so pausing keeps
    /// the current one up and seeking shows whatever is scheduled there.
    fn live_comment<'s>(&self, state: &'s State) -> Option<&'s SoundCloudComment> {
        if self.duration.is_zero() {
            return None;
        }
        let position_ms = self.duration.mul_f32(self.progress).as_millis() as u64;
        scheduled_comment(&state.live_schedule, position_ms).map(|i| &state.comments[i])
    }

    /// Small markers along the bottom strip. Called only when the marker
    /// cache is (re)built.
    fn fill_markers(&self, frame: &mut Frame) {
        let Size { width, height } = frame.size();
        let y = height - MARKER_SIZE - MARKER_BOTTOM_INSET;
        let path = Path::new(|builder| {
            let mut last_x = f32::NEG_INFINITY;
            for timestamp in self.comments.iter().filter_map(|c| c.timestamp) {
                let Some(x) = self.comment_x(timestamp, width) else {
                    return;
                };
                // Skip markers that would overlap the previous one
                if x - last_x < 1.0 {
                    continue;
                }
                last_x = x;
                builder.rectangle(
                    Point::new(x - MARKER_SIZE / 2.0, y),
                    Size::new(MARKER_SIZE, MARKER_SIZE),
                );
            }
        });
        frame.fill(&path, MARKER_COLOR);
    }

    /// Highlighted marker plus a "username: body" tooltip centred on it.
    /// Drawn in local coordinates.
    /// The box is vertically centred, but never higher than just below the
    /// hover mm:ss label (at 100px it spans ~35-65px, the label 2-20px), and
    /// clamped horizontally inside the bounds.
    fn draw_comment_tooltip(&self, frame: &mut Frame, comment: &SoundCloudComment) {
        let Size { width, height } = frame.size();
        let Some(marker_x) = comment.timestamp.and_then(|t| self.comment_x(t, width)) else {
            return;
        };

        let size = MARKER_SIZE + 2.0;
        frame.fill_rectangle(
            Point::new(
                marker_x - size / 2.0,
                height - size - MARKER_BOTTOM_INSET + 1.0,
            ),
            Size::new(size, size),
            MARKER_HOVER_COLOR,
        );

        let glyph_w = COMMENT_TEXT_SIZE * GLYPH_WIDTH_FACTOR;
        let max_chars = (((COMMENT_MAX_WIDTH - 2.0 * COMMENT_PADDING) / glyph_w) as usize).max(8);
        let body = comment
            .body
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let content = truncate(&format!("{}: {}", comment.user.username, body), max_chars);

        let text_w = content.chars().count() as f32 * glyph_w;
        let box_w = (text_w + 2.0 * COMMENT_PADDING).min(width);
        let box_h = COMMENT_TEXT_SIZE * 1.3 + 2.0 * COMMENT_PADDING;
        let box_x = (marker_x - box_w / 2.0).clamp(0.0, (width - box_w).max(0.0));
        let box_y = ((height - box_h) / 2.0).max(LABEL_TOP + TOOLTIP_HEIGHT + COMMENT_LABEL_GAP);

        frame.fill(
            &Path::rounded_rectangle(
                Point::new(box_x, box_y),
                Size::new(box_w, box_h),
                4.0.into(),
            ),
            TOOLTIP_BG,
        );
        frame.fill_text(Text {
            content,
            position: Point::new(box_x + COMMENT_PADDING, box_y + COMMENT_PADDING),
            max_width: box_w - COMMENT_PADDING,
            color: TOOLTIP_FG,
            size: COMMENT_TEXT_SIZE.into(),
            shaping: Shaping::Advanced,
            ..Text::default()
        });
    }
}

/// Finds the comment nearest `target_ms` within `tolerance_ms`, by binary
/// search. `comments` must be sorted by timestamp; untimed comments sort first
/// and are never matched.
fn comment_near(
    comments: &[SoundCloudComment],
    target_ms: u64,
    tolerance_ms: u64,
) -> Option<usize> {
    // First comment at or after the target
    let idx = comments.partition_point(|c| c.timestamp.is_none_or(|t| t < target_ms));
    let distance = |i: usize| {
        comments
            .get(i)
            .and_then(|c| c.timestamp)
            .map(|t| (i, t.abs_diff(target_ms)))
    };
    [idx.checked_sub(1).and_then(distance), distance(idx)]
        .into_iter()
        .flatten()
        .filter(|&(_, d)| d <= tolerance_ms)
        .min_by_key(|&(_, d)| d)
        .map(|(i, _)| i)
}

/// One entry of the live-comment schedule: comment `index` shows from
/// `start_ms` for `LIVE_COMMENT_WINDOW`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LiveSlot {
    start_ms: u64,
    index: usize,
}

fn live_schedule(comments: &[SoundCloudComment]) -> Vec<LiveSlot> {
    build_live_schedule(comments, LIVE_COMMENT_WINDOW.as_millis() as u64)
}

/// "Hold then catch up": each slot shows one comment for `window_ms`, with no
/// backlog. A slot starts at `t = max(next unseen timestamp, previous slot's
/// end)` and shows the newest comment with timestamp `<= t` that no earlier
/// slot has passed over (latest timestamp, ties broken by highest id, since
/// SoundCloud ids grow over time). So:
/// - with nothing showing, the next comment shows at its own timestamp (the
///   newest of any posted at that same timestamp);
/// - when a slot expires, the newest comment posted during it takes over
///   straight away, and the older ones are skipped (they keep their markers
///   and still show on hover).
///
/// The shown comment is therefore never posted more than `window_ms` before
/// its slot starts. `comments` must be sorted by timestamp, untimed ones first
/// (they are ignored).
fn build_live_schedule(comments: &[SoundCloudComment], window_ms: u64) -> Vec<LiveSlot> {
    let ts = |i: usize| comments[i].timestamp.unwrap_or_default();
    let mut schedule: Vec<LiveSlot> = Vec::new();
    // First comment no slot has shown or passed over yet
    let mut next = comments.partition_point(|c| c.timestamp.is_none());
    while next < comments.len() {
        let start_ms = schedule
            .last()
            .map_or(ts(next), |prev| ts(next).max(prev.start_ms + window_ms));
        // Every unseen comment posted by `start_ms` is a candidate
        let end = next + comments[next..].partition_point(|c| c.timestamp <= Some(start_ms));
        let index = (next..end)
            .max_by_key(|&i| (ts(i), comments[i].id))
            .expect("at least comments[next] is posted by start_ms");
        schedule.push(LiveSlot { start_ms, index });
        next = end;
    }
    schedule
}

/// The comment index whose slot covers `position_ms`
/// (`start <= position < start + window`), by binary search on start.
fn scheduled_comment(schedule: &[LiveSlot], position_ms: u64) -> Option<usize> {
    let window_ms = LIVE_COMMENT_WINDOW.as_millis() as u64;
    let idx = schedule.partition_point(|slot| slot.start_ms <= position_ms);
    let slot = schedule.get(idx.checked_sub(1)?)?;
    (position_ms - slot.start_ms < window_ms).then_some(slot.index)
}

/// See [`Waveform::preview_span`]. `split` sits on a bar boundary.
fn preview_span(split: f32, hover_x: f32, bar_width: f32, bars: usize) -> Option<(f32, f32)> {
    let (start, end) = if hover_x >= split {
        (split, hover_x)
    } else {
        (hover_x, split)
    };
    if bar_width <= 0.0 || end <= start || bars == 0 {
        return None;
    }
    // Small epsilon: `split` sits exactly on a bar boundary, and float error
    // there must not pull in a neighbouring bar.
    let first = (start / bar_width - 1e-3).ceil().max(0.0) as usize;
    let last = ((end / bar_width - 1e-3).ceil().max(0.0) as usize).min(bars);
    (first < last).then_some((first as f32 * bar_width, last as f32 * bar_width))
}

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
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
        tree::State::new(State::new(self))
    }

    fn diff(&self, tree: &mut Tree) {
        tree.state.downcast_mut::<State>().sync(self);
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

        // Hover preview: the cached preview layer clipped to the hovered span,
        // above the halves (and below the markers).
        if let Some((x0, x1)) = state
            .hover_x
            .and_then(|x| self.preview_span(bounds.width, x))
        {
            let preview = state
                .preview
                .draw(renderer, size, |frame| self.fill_bars(frame, PREVIEW_COLOR));
            let clip = Rectangle {
                x: bounds.x + x0,
                width: x1 - x0,
                ..bounds
            };
            renderer.with_layer(clip, |renderer| {
                renderer.with_translation(origin, |renderer| renderer.draw_geometry(preview));
            });
        }

        // Comment markers: cached, rebuilt only when comments/duration/size
        // change. Own layer after the halves, so they render above the bars;
        // the hover overlay's later layer still goes above them.
        if !self.comments.is_empty() && !self.duration.is_zero() {
            let markers = state
                .markers
                .draw(renderer, size, |frame| self.fill_markers(frame));
            renderer.with_layer(bounds, |renderer| {
                renderer.with_translation(origin, |renderer| renderer.draw_geometry(markers));
            });
        }

        // --- 2. Per-frame overlays (never cached) ---
        self.draw_overlays(state, renderer, bounds, cursor);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        _renderer: &Renderer,
        _clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        _viewport: &Rectangle,
    ) {
        let bounds = layout.bounds();
        let state = tree.state.downcast_mut::<State>();
        match event {
            Event::Mouse(mouse::Event::ButtonPressed(mouse::Button::Left)) => {
                if let Some(position) = cursor.position_in(bounds) {
                    let percent = (position.x / bounds.width * 100.0).clamp(0.0, 100.0);
                    shell.publish(Message::SeekToPosition(percent));
                    shell.capture_event();
                }
            }
            Event::Mouse(mouse::Event::CursorMoved { .. }) => {
                let hover = cursor.position_in(bounds).map(|p| p.x);
                if hover != state.hover_x {
                    state.hover_x = hover;
                    shell.request_redraw();
                }
            }
            Event::Mouse(mouse::Event::CursorLeft) if state.hover_x.take().is_some() => {
                shell.request_redraw();
            }
            _ => {}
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
/// * `duration` - Track duration, used for the hover time label
///
/// Returns a [`Waveform`], which converts into an `Element`. Chain builder
/// methods on it for further options.
pub fn get_waveform_widget(
    waveform_peaks: Option<Arc<[f32]>>,
    progress: f32,
    duration: Duration,
) -> Waveform {
    Waveform::new(waveform_peaks, progress, duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(id: u64, timestamp: Option<u64>) -> SoundCloudComment {
        SoundCloudComment {
            id,
            body: String::new(),
            timestamp,
            user: Default::default(),
        }
    }

    #[test]
    fn finds_nearest_comment_within_tolerance() {
        let comments = [
            comment(1, Some(1_000)),
            comment(2, Some(5_000)),
            comment(3, Some(5_400)),
            comment(4, Some(20_000)),
        ];
        assert_eq!(comment_near(&comments, 5_100, 500), Some(1));
        assert_eq!(comment_near(&comments, 5_300, 500), Some(2));
        assert_eq!(comment_near(&comments, 0, 1_000), Some(0));
        assert_eq!(comment_near(&comments, 25_000, 6_000), Some(3));
        assert_eq!(comment_near(&comments, 12_000, 500), None);
    }

    fn starts(schedule: &[LiveSlot]) -> Vec<(u64, usize)> {
        schedule.iter().map(|s| (s.start_ms, s.index)).collect()
    }

    /// Window used by the schedule tests; matches `LIVE_COMMENT_WINDOW`, which
    /// `scheduled_comment` uses.
    const W: u64 = 2_000;

    #[test]
    fn window_constant_matches_tests() {
        assert_eq!(LIVE_COMMENT_WINDOW.as_millis() as u64, W);
    }

    #[test]
    fn schedule_burst_at_one_timestamp_shows_highest_id_once() {
        // Ids out of order within the burst; no backlog afterwards
        let comments = [
            comment(7, Some(1_000)),
            comment(42, Some(1_000)),
            comment(3, Some(1_000)),
            comment(9, Some(1_000)),
        ];
        let schedule = build_live_schedule(&comments, W);
        assert_eq!(starts(&schedule), vec![(1_000, 1)]);
        assert_eq!(scheduled_comment(&schedule, 999), None);
        assert_eq!(scheduled_comment(&schedule, 1_000), Some(1));
        assert_eq!(scheduled_comment(&schedule, 2_999), Some(1));
        assert_eq!(scheduled_comment(&schedule, 3_000), None);
    }

    #[test]
    fn schedule_dense_stream_shows_newest_every_window() {
        // One comment every 500ms from 0 to 10s
        let comments: Vec<_> = (0..=20).map(|i| comment(i, Some(i * 500))).collect();
        let schedule = build_live_schedule(&comments, W);
        // 0 at its timestamp, then at each expiry the newest posted by then
        assert_eq!(
            starts(&schedule),
            vec![
                (0, 0),
                (2_000, 4),
                (4_000, 8),
                (6_000, 12),
                (8_000, 16),
                (10_000, 20)
            ]
        );
        assert_eq!(scheduled_comment(&schedule, 5_999), Some(8));
        assert_eq!(scheduled_comment(&schedule, 11_999), Some(20));
        assert_eq!(scheduled_comment(&schedule, 12_000), None);
    }

    #[test]
    fn schedule_catch_up_prefers_latest_timestamp_then_id() {
        let comments = [
            comment(1, Some(0)),
            comment(50, Some(500)),
            comment(2, Some(1_800)),
            comment(3, Some(1_800)),
            // Posted after the first slot ends: not a candidate at t=2000
            comment(99, Some(2_100)),
        ];
        let schedule = build_live_schedule(&comments, W);
        // At 2000: newest in (0, 2000] is ts 1800, id 3 beats id 2 (id 50 is
        // higher but older). At 4000: 2100 is the only one left.
        assert_eq!(starts(&schedule), vec![(0, 0), (2_000, 3), (4_000, 4)]);
    }

    #[test]
    fn schedule_lag_never_exceeds_window() {
        // Deterministic pseudo-random input: bursts, ties and gaps over 10 min
        let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
        let mut rand = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        // Coarse timestamps so many share one; random ids so tie order is
        // arbitrary after sorting by timestamp only, as stream.rs does
        let mut comments: Vec<_> = (0..3_000)
            .map(|_| {
                let ts = rand(600) * 1_000 + rand(4) * 250;
                comment(rand(1_000_000), Some(ts))
            })
            .collect();
        comments.sort_by_key(|c| c.timestamp);
        let key = |c: &SoundCloudComment| (c.timestamp.unwrap(), c.id);

        let schedule = build_live_schedule(&comments, W);
        assert!(!schedule.is_empty());
        for (k, slot) in schedule.iter().enumerate() {
            let shown = &comments[slot.index];
            let ts = shown.timestamp.unwrap();
            // Shown no earlier than posted, and never more than W behind
            assert!(ts <= slot.start_ms && slot.start_ms - ts < W, "slot {k}");
            // It's the newest of everything posted by its start
            let newest = comments
                .iter()
                .filter(|c| c.timestamp.unwrap() <= slot.start_ms)
                .map(key)
                .max()
                .unwrap();
            assert_eq!(key(shown), newest, "slot {k}");
            // Slots don't overlap, and a slot after a gap starts on a comment
            if let Some(prev) = k.checked_sub(1).map(|p| schedule[p]) {
                assert!(slot.start_ms >= prev.start_ms + W, "slot {k}");
                if slot.start_ms > prev.start_ms + W {
                    assert_eq!(slot.start_ms, ts, "slot {k}");
                }
            }
        }
        // Every comment is shown or passed over: nothing after the last slot
        let last = schedule.last().unwrap();
        assert!(
            comments
                .iter()
                .all(|c| c.timestamp.unwrap() <= last.start_ms)
        );
    }

    #[test]
    fn schedule_keeps_spaced_comments_at_their_timestamps() {
        let comments = [comment(1, Some(1_000)), comment(2, Some(10_000))];
        let schedule = build_live_schedule(&comments, W);
        assert_eq!(starts(&schedule), vec![(1_000, 0), (10_000, 1)]);
        // Gap between windows shows nothing
        assert_eq!(scheduled_comment(&schedule, 3_000), None);
        assert_eq!(scheduled_comment(&schedule, 9_999), None);
        assert_eq!(scheduled_comment(&schedule, 10_500), Some(1));
    }

    #[test]
    fn schedule_empty_and_untimed() {
        assert!(build_live_schedule(&[], W).is_empty());
        assert_eq!(scheduled_comment(&[], 1_000), None);
        let untimed = [comment(1, None), comment(2, None)];
        assert!(build_live_schedule(&untimed, W).is_empty());
        let mixed = [comment(1, None), comment(2, Some(5_000))];
        let schedule = build_live_schedule(&mixed, W);
        assert_eq!(starts(&schedule), vec![(5_000, 1)]);
        assert_eq!(scheduled_comment(&schedule, 4_000), None);
        assert_eq!(scheduled_comment(&schedule, 6_000), Some(1));
    }

    #[test]
    fn preview_span_covers_bars_between_split_and_cursor() {
        // 10px bars, split after bar 3 (x = 30)
        assert_eq!(preview_span(30.0, 55.0, 10.0, 10), Some((30.0, 60.0)));
        // Cursor before the split: bars from the cursor up to the split
        assert_eq!(preview_span(30.0, 12.0, 10.0, 10), Some((20.0, 30.0)));
        // Float error at the split must not pull in a neighbouring bar
        assert_eq!(preview_span(30.000_002, 40.0, 10.0, 10), Some((30.0, 40.0)));
        // Clamped to the last bar
        assert_eq!(preview_span(30.0, 1_000.0, 10.0, 10), Some((30.0, 100.0)));
        // Nothing to preview
        assert_eq!(preview_span(30.0, 30.0, 10.0, 10), None);
        assert_eq!(preview_span(0.0, 50.0, 10.0, 0), None);
        assert_eq!(preview_span(0.0, 50.0, 0.0, 10), None);
    }

    #[test]
    fn ignores_untimed_and_empty_comments() {
        assert_eq!(comment_near(&[], 100, 1_000), None);
        let comments = [comment(1, None), comment(2, Some(3_000))];
        assert_eq!(comment_near(&comments, 0, 500), None);
        assert_eq!(comment_near(&comments, 2_800, 500), Some(1));
    }
}
