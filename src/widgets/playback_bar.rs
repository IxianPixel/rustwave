use crate::Message;
use crate::config;
use crate::utilities::{DurationFormat, get_asset_path};
use crate::widgets;
use iced::widget::image::Handle;
use iced::{
    Color, Element, Length,
    alignment::Vertical,
    widget::{Space, Svg, button, column, container, image, row, rule, slider, svg, text, tooltip},
};
use std::sync::Arc;
use std::time::Duration;

/// Wraps a control in a labelled tooltip shown after a short hover delay.
fn tip<'a>(content: impl Into<Element<'a, Message>>, label: &'a str) -> Element<'a, Message> {
    tooltip(content, text(label), tooltip::Position::Top)
        .gap(6)
        .padding(8)
        .delay(Duration::from_millis(350))
        .style(container::rounded_box)
        .into()
}

/// Renders the playback control bar with album art, track info, and controls
#[allow(clippy::too_many_arguments)]
pub fn get_playback_bar<'a>(
    artwork: Option<Handle>,
    artwork_opacity: f32,
    title: &'a str,
    user: &'a str,
    track_position: Duration,
    track_duration: Duration,
    progress_bar_value: f32,
    stream_loading: bool,
    is_playing: bool,
    current_position: Option<usize>,
    queue_length: usize,
    waveform_peaks: Option<std::sync::Arc<[f32]>>,
    comments: Arc<[crate::models::SoundCloudComment]>,
    settings: &config::AppSettings,
) -> iced::Element<'a, Message> {
    let album_image = if let Some(handle) = artwork {
        image(handle).width(100).height(100)
    } else {
        image("placeholder.png").width(100).height(100)
    }
    .opacity(artwork_opacity)
    .scale(0.85 + 0.15 * artwork_opacity);

    let show_comments = settings.show_comments;

    let queue_text = if let Some(current_pos) = current_position {
        text(format!("Queue: {} of {}", current_pos + 1, queue_length))
    } else {
        text("Queue: Empty")
    };

    column![
        container(row![
            album_image,
            column![
                text("Playback").size(24),
                if stream_loading {
                    text("Loading stream...")
                } else {
                    text(format!("Now Playing: {}", title)).shaping(text::Shaping::Auto)
                },
                text(format!("User: {}", user)).shaping(text::Shaping::Auto),
                text(format!(
                    "{} / {}",
                    track_position.format_as_mmss(),
                    track_duration.format_as_mmss()
                )),
            ]
            .padding(5),
            Space::new().width(Length::Fill),
            container(
                column![
                    row![
                        tip(
                            button(
                                Svg::new(get_asset_path("assets/previous.svg"))
                                    .width(22)
                                    .height(22)
                                    .style(|_theme, _status| svg::Style {
                                        color: Some(Color::from_rgb(1.0, 1.0, 1.0)),
                                    }),
                            )
                            .on_press(Message::PreviousTrack),
                            "Previous track",
                        ),
                        tip(
                            button(
                                Svg::new(get_asset_path(if is_playing {
                                    "assets/pause.svg"
                                } else {
                                    "assets/play.svg"
                                }))
                                .width(22)
                                .height(22)
                                .style(|_theme, _status| svg::Style {
                                    color: Some(Color::from_rgb(1.0, 1.0, 1.0)),
                                }),
                            )
                            .on_press(Message::PlayPausePlayback),
                            if is_playing { "Pause" } else { "Play" },
                        ),
                        tip(
                            button(
                                Svg::new(get_asset_path("assets/next.svg"))
                                    .width(22)
                                    .height(22)
                                    .style(|_theme, _status| svg::Style {
                                        color: Some(Color::from_rgb(1.0, 1.0, 1.0)),
                                    }),
                            )
                            .on_press(Message::NextTrack),
                            "Next track",
                        ),
                        tip(
                            button(
                                Svg::new(get_asset_path(match settings.repeat_mode {
                                    config::RepeatMode::All => "assets/repeat.svg",
                                    config::RepeatMode::One => "assets/repeat_one.svg",
                                }))
                                .width(22)
                                .height(22)
                                .style(|_theme, _status| svg::Style {
                                    color: Some(Color::from_rgb(1.0, 1.0, 1.0)),
                                }),
                            )
                            .on_press(Message::ToggleRepeatMode),
                            match settings.repeat_mode {
                                config::RepeatMode::All => "Repeat: all",
                                config::RepeatMode::One => "Repeat: one",
                            },
                        ),
                        tip(
                            button(
                                // Off: crossed-out bubble, slightly dimmed
                                Svg::new(get_asset_path(if show_comments {
                                    "assets/comment.svg"
                                } else {
                                    "assets/comment_off.svg"
                                }))
                                .width(22)
                                .height(22)
                                .style(move |_theme, _status| svg::Style {
                                    color: Some(if show_comments {
                                        Color::from_rgb(1.0, 1.0, 1.0)
                                    } else {
                                        Color::from_rgba(1.0, 1.0, 1.0, 0.6)
                                    }),
                                }),
                            )
                            .on_press(Message::ToggleShowComments),
                            if show_comments {
                                "Comments: shown"
                            } else {
                                "Comments: hidden"
                            },
                        ),
                    ]
                    .spacing(5),
                    queue_text,
                    row![
                        tip(
                            button(
                                Svg::new(get_asset_path("assets/feed.svg"))
                                    .width(22)
                                    .height(22)
                                    .style(|_theme, _status| svg::Style {
                                        color: Some(Color::from_rgb(1.0, 1.0, 1.0)),
                                    }),
                            )
                            .on_press(Message::NavigateToFeed),
                            "Feed",
                        ),
                        tip(
                            button(
                                Svg::new(get_asset_path("assets/heart.svg"))
                                    .width(22)
                                    .height(22)
                                    .style(|_theme, _status| svg::Style {
                                        color: Some(Color::from_rgb(1.0, 1.0, 1.0)),
                                    }),
                            )
                            .on_press(Message::NavigateToLikes),
                            "Likes",
                        ),
                        tip(
                            button(
                                Svg::new(get_asset_path("assets/search.svg"))
                                    .width(22)
                                    .height(22)
                                    .style(|_theme, _status| svg::Style {
                                        color: Some(Color::from_rgb(1.0, 1.0, 1.0)),
                                    }),
                            )
                            .on_press(Message::NavigateToSearch),
                            "Search",
                        ),
                    ]
                    .spacing(5),
                ]
                .spacing(5)
                .padding(5)
            ),
        ],)
        .align_y(Vertical::Center),
        rule::horizontal(5.0),
        if matches!(settings.seekbar_type, config::SeekbarType::Slider) {
            row![
                slider(0.0..=100.0, progress_bar_value, Message::SeekToPosition)
                    .width(Length::Fill)
                    .step(0.1),
            ]
            .padding(5)
        } else {
            let waveform = widgets::get_waveform_widget(
                waveform_peaks,
                progress_bar_value / 100.0,
                track_duration,
            );
            if show_comments {
                row![waveform.comments(comments)]
            } else {
                row![waveform]
            }
        },
        rule::horizontal(5.0),
    ]
    .into()
}
