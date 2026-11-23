use std::time::{Duration, Instant};

use crate::managers::{AudioManager, QueueManager};
use crate::pages::AuthPage;
use iced::animation::Animation;
use iced::widget::image::Handle;
use iced::{
    Event, Length, Padding, Subscription, Task,
    event::{self, Status},
    keyboard::{Event::KeyPressed, Key, key::Named},
    time,
    widget::{column, container},
    window,
};

fn main() -> iced::Result {
    // Only initialize tracing in debug builds, filtered to only rustwave logs
    #[cfg(debug_assertions)]
    tracing_subscriber::fmt()
        .with_env_filter("rustwave=debug")
        .init();

    // Load the application icon
    let icon = window::icon::from_file_data(include_bytes!("../assets/icon.png"), None).ok();

    iced::application(MyApp::new, MyApp::update, MyApp::view)
        .title("Rustwave")
        .theme(|_: &MyApp| iced::Theme::CatppuccinMocha)
        .subscription(MyApp::subscription)
        .window(window::Settings {
            icon,
            // Extend the catppuccin background up into the titlebar: make the
            // native macOS titlebar transparent and draw content behind it.
            // These fields only exist on macOS, so gate them per-target and
            // fall back to platform defaults elsewhere.
            platform_specific: window::settings::PlatformSpecific {
                #[cfg(target_os = "macos")]
                title_hidden: true,
                #[cfg(target_os = "macos")]
                titlebar_transparent: true,
                #[cfg(target_os = "macos")]
                fullsize_content_view: true,
                ..Default::default()
            },
            ..Default::default()
        })
        .run()
}

mod config;
mod constants;
mod managers;
mod models;
mod pages;
mod soundcloud;
mod utilities;
mod widgets;

#[derive(Debug, Clone)]
enum Message {
    LikesPage(pages::LikesPageMessage),
    AuthPage(pages::AuthPageMessage),
    SearchPage(pages::SearchPageMessage),
    FeedPage(pages::FeedPageMessage),
    UserPage(pages::UserPageMessage),
    PlaylistPage(pages::PlaylistPageMessage),
    PlayPausePlayback,
    SeekForwards,
    SeekBackwards,
    UiTick,
    SeekToPosition(f32),
    MediaControlEvent(souvlaki::MediaControlEvent),
    NextTrack,
    PreviousTrack,
    ToggleRepeatMode,
    ToggleShowComments,
    TrackEnded,
    StartQueue(
        crate::models::SoundCloudTrack,
        Vec<crate::models::SoundCloudTrack>,
        crate::soundcloud::TokenManager,
    ),
    QueueStreamDownloaded(
        std::sync::Arc<crate::managers::audio_buffer::SharedAudioBuffer>,
        Option<Handle>,
        Option<std::sync::Arc<[f32]>>,
        std::sync::Arc<[crate::models::SoundCloudComment]>, // timed comments, sorted by timestamp
        crate::soundcloud::TokenManager,
    ),
    QueueStreamFailed(String, crate::soundcloud::TokenManager),
    NextTrackPrefetched(
        u64, // track id the prefetch was for
        std::sync::Arc<crate::managers::audio_buffer::SharedAudioBuffer>,
        Option<Handle>,
        Option<std::sync::Arc<[f32]>>,
        std::sync::Arc<[crate::models::SoundCloudComment]>, // timed comments, sorted by timestamp
        crate::soundcloud::TokenManager,
    ),
    NextTrackPrefetchFailed(String, crate::soundcloud::TokenManager),
    NavigateToSearch,
    NavigateToLikes,
    NavigateToFeed,
}

trait Page {
    fn update(&mut self, message: Message) -> (Option<Box<dyn Page>>, Task<Message>);
    fn view(&self) -> iced::Element<'_, Message>;
    /// Whether the page has an active animation that needs frame-by-frame redraws.
    fn is_animating(&self) -> bool {
        false
    }
}

/// A prefetched stream for the next queue track, ready to play instantly
struct PrefetchedTrack {
    track_id: u64,
    buffer: std::sync::Arc<crate::managers::audio_buffer::SharedAudioBuffer>,
    artwork: Option<Handle>,
    waveform_peaks: Option<std::sync::Arc<[f32]>>,
    comments: std::sync::Arc<[crate::models::SoundCloudComment]>,
}

struct MyApp {
    page: Box<dyn Page>,
    title: String,
    user: String,
    artwork: Option<Handle>,
    artwork_anim: Animation<bool>, // Drives the fade/pop-in when artwork changes
    waveform_peaks: Option<std::sync::Arc<[f32]>>, // Peak data for canvas rendering
    comments: std::sync::Arc<[crate::models::SoundCloudComment]>, // Current track's timed comments, sorted by timestamp
    audio_manager: AudioManager,
    queue_manager: QueueManager,
    pending_stream_download: bool, // Flag to track if we're downloading the next track
    token_manager: Option<crate::soundcloud::TokenManager>, // Store token manager for queue operations
    settings: config::AppSettings,
    prefetched_track: Option<PrefetchedTrack>, // Buffered stream for the next queue track
    prefetch_in_flight: Option<u64>,           // Track id of a prefetch currently downloading
}

impl MyApp {
    // Helper method to start downloading and playing a track
    fn start_track_download(
        &mut self,
        track: &crate::models::SoundCloudTrack,
        token_manager: crate::soundcloud::TokenManager,
    ) -> Task<Message> {
        if track.stream_url.is_none() {
            return Task::none();
        }

        self.title = track.title.clone();
        self.user = track.user.username.clone();
        self.audio_manager.track_duration = Duration::from_millis(track.duration);
        // The old track's comments would be misplaced against the new duration
        self.comments = std::sync::Arc::from([]);
        self.audio_manager.stream_loading = true;
        self.audio_manager.sink.clear();
        self.pending_stream_download = true;

        // Use the prefetched stream if it's for this track; otherwise it's
        // stale, so stop its download
        if let Some(prefetched) = self.prefetched_track.take() {
            if prefetched.track_id == track.id {
                return Task::done(Message::QueueStreamDownloaded(
                    prefetched.buffer,
                    prefetched.artwork,
                    prefetched.waveform_peaks,
                    prefetched.comments,
                    token_manager,
                ));
            }
            prefetched.buffer.cancel();
        }

        let track_clone = track.clone();
        Task::perform(
            async move { crate::managers::download_track_stream(token_manager, &track_clone).await },
            |result| match result {
                Ok((track_data, image_handle, waveform_peaks, comments, token_manager)) => {
                    Message::QueueStreamDownloaded(
                        track_data,
                        image_handle,
                        waveform_peaks,
                        comments,
                        token_manager,
                    )
                }
                Err((error, token_manager)) => Message::QueueStreamFailed(error, token_manager),
            },
        )
    }

    /// Start prefetching the next queue track's stream, if there is one and
    /// it isn't already prefetched or in flight
    fn start_next_track_prefetch(&mut self) -> Task<Message> {
        let Some(next) = self.queue_manager.peek_next() else {
            return Task::none();
        };
        if next.stream_url.is_none() {
            return Task::none();
        }
        let next_id = next.id;
        if self
            .prefetched_track
            .as_ref()
            .is_some_and(|p| p.track_id == next_id)
            || self.prefetch_in_flight == Some(next_id)
        {
            return Task::none();
        }
        let Some(token_manager) = self.token_manager.clone() else {
            return Task::none();
        };

        self.prefetch_in_flight = Some(next_id);
        let track = next.clone();
        Task::perform(
            async move { crate::managers::prefetch_track_stream(token_manager, &track).await },
            move |result| match result {
                Ok((buffer, artwork, waveform_peaks, comments, token_manager)) => {
                    Message::NextTrackPrefetched(
                        next_id,
                        buffer,
                        artwork,
                        waveform_peaks,
                        comments,
                        token_manager,
                    )
                }
                Err((error, token_manager)) => {
                    Message::NextTrackPrefetchFailed(error, token_manager)
                }
            },
        )
    }

    fn new() -> (Self, Task<Message>) {
        // The auth page immediately tries to restore a cached session, so
        // returning users skip the login screen entirely.
        let (auth_page, auth_task) = AuthPage::new();
        (
            Self {
                page: Box::new(auth_page),
                title: "Nothing".to_string(),
                user: "Nothing".to_string(),
                artwork: None,
                artwork_anim: Animation::new(true),
                waveform_peaks: None,
                comments: std::sync::Arc::from([]),
                audio_manager: AudioManager::new(),
                queue_manager: QueueManager::new(),
                pending_stream_download: false,
                token_manager: None,
                settings: config::load_settings(),
                prefetched_track: None,
                prefetch_in_flight: None,
            },
            auth_task,
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        let (maybe_page, page_task) = self.page.update(message.clone());
        if let Some(page) = maybe_page {
            self.page = page;
        }

        // Handle the main app messages
        let app_task = match message {
            Message::StartQueue(track, tracks, token_manager) => {
                // Store the token manager for future queue operations
                self.token_manager = Some(token_manager.clone());

                // Initialize the queue starting from the selected track
                self.queue_manager.start_queue_from_track(track.id, tracks);

                // Start playing the first track in the queue
                if let Some(current_track) = self.queue_manager.current_track().cloned() {
                    self.start_track_download(&current_track, token_manager)
                } else {
                    Task::none()
                }
            }
            Message::QueueStreamDownloaded(
                track_data,
                image_handle,
                waveform_peaks,
                comments,
                token_manager,
            ) => {
                // Update stored token manager
                self.token_manager = Some(token_manager);
                // Store waveform peak data and comments
                self.waveform_peaks = waveform_peaks;
                self.comments = comments;

                // Load the track using AudioManager
                if let Err(e) = self.audio_manager.load_track(track_data) {
                    eprintln!("Failed to load track: {}", e);
                    self.pending_stream_download = false;
                    return Task::none();
                }

                self.pending_stream_download = false;
                self.artwork = image_handle;

                // Fade and pop the new artwork in.
                self.artwork_anim = Animation::new(false).duration(Duration::from_millis(350));
                self.artwork_anim.go_mut(true, Instant::now());

                // Update media controls metadata
                self.audio_manager.update_metadata(
                    &self.title,
                    &self.user,
                    self.audio_manager.track_duration,
                );

                // Start buffering the next queue track so it can play instantly
                self.start_next_track_prefetch()
            }
            Message::NextTrackPrefetched(
                track_id,
                buffer,
                artwork,
                waveform_peaks,
                comments,
                token_manager,
            ) => {
                self.token_manager = Some(token_manager);
                self.prefetch_in_flight = None;

                // Only keep the prefetch if it's still the next track in the queue
                if self
                    .queue_manager
                    .peek_next()
                    .is_some_and(|t| t.id == track_id)
                {
                    if let Some(old) = self.prefetched_track.replace(PrefetchedTrack {
                        track_id,
                        buffer,
                        artwork,
                        waveform_peaks,
                        comments,
                    }) {
                        old.buffer.cancel();
                    }
                } else {
                    buffer.cancel();
                }
                Task::none()
            }
            Message::NextTrackPrefetchFailed(error, token_manager) => {
                // Non-fatal: the track will download normally when played
                eprintln!("Failed to prefetch next track: {}", error);
                self.prefetch_in_flight = None;
                self.token_manager = Some(token_manager);
                Task::none()
            }
            Message::QueueStreamFailed(error, token_manager) => {
                eprintln!("Failed to download stream: {}", error);
                self.audio_manager.stream_loading = false;
                self.pending_stream_download = false;
                // Update stored token manager
                self.token_manager = Some(token_manager);
                Task::none()
            }
            Message::PlayPausePlayback => {
                self.audio_manager.toggle_play_pause();
                Task::none()
            }
            Message::SeekForwards => {
                self.audio_manager.seek_forward(Duration::from_secs(10));
                Task::none()
            }
            Message::SeekBackwards => {
                self.audio_manager.seek_backward(Duration::from_secs(10));
                Task::none()
            }
            Message::UiTick => {
                // Check for media control events
                if let Ok(event) = self.audio_manager.media_event_receiver.try_recv() {
                    // Process the media control event
                    return Task::done(Message::MediaControlEvent(event));
                }

                // Update playback position
                self.audio_manager.update_position();

                // Check if track has ended
                if self.audio_manager.has_track_ended() && !self.pending_stream_download {
                    return Task::done(Message::TrackEnded);
                }

                Task::none()
            }
            Message::SeekToPosition(percent) => {
                self.audio_manager.seek_to_position(percent);
                Task::none()
            }
            Message::MediaControlEvent(event) => {
                match event {
                    souvlaki::MediaControlEvent::Play => {
                        self.audio_manager.play();
                    }
                    souvlaki::MediaControlEvent::Pause => {
                        self.audio_manager.pause();
                    }
                    souvlaki::MediaControlEvent::Toggle => {
                        self.audio_manager.toggle_play_pause();
                    }
                    souvlaki::MediaControlEvent::Next => {
                        return self.update(Message::NextTrack);
                    }
                    souvlaki::MediaControlEvent::Previous => {
                        return self.update(Message::PreviousTrack);
                    }
                    souvlaki::MediaControlEvent::SeekBy(direction, offset) => match direction {
                        souvlaki::SeekDirection::Forward => {
                            self.audio_manager.seek_forward(offset);
                        }
                        souvlaki::SeekDirection::Backward => {
                            self.audio_manager.seek_backward(offset);
                        }
                    },
                    souvlaki::MediaControlEvent::SetPosition(position) => {
                        if !self.audio_manager.is_empty() {
                            let _ = self.audio_manager.sink.try_seek(position.0);
                        }
                    }
                    _ => {}
                }
                Task::none()
            }
            Message::NextTrack => {
                if let Some(next_track) = self.queue_manager.next_track().cloned() {
                    if let Some(token_manager) = self.token_manager.clone() {
                        self.start_track_download(&next_track, token_manager)
                    } else {
                        eprintln!("No token manager available for next track");
                        Task::none()
                    }
                } else {
                    Task::none()
                }
            }
            Message::PreviousTrack => {
                if let Some(prev_track) = self.queue_manager.previous_track().cloned() {
                    if let Some(token_manager) = self.token_manager.clone() {
                        self.start_track_download(&prev_track, token_manager)
                    } else {
                        eprintln!("No token manager available for previous track");
                        Task::none()
                    }
                } else {
                    Task::none()
                }
            }
            Message::ToggleRepeatMode => {
                self.settings.repeat_mode = self.settings.repeat_mode.toggle();

                if let Err(e) = config::save_settings(&self.settings) {
                    eprintln!("Failed to save settings: {}", e);
                }

                Task::none()
            }
            Message::ToggleShowComments => {
                self.settings.show_comments = !self.settings.show_comments;

                if let Err(e) = config::save_settings(&self.settings) {
                    eprintln!("Failed to save settings: {}", e);
                }

                Task::none()
            }
            Message::TrackEnded => {
                match self.settings.repeat_mode {
                    config::RepeatMode::One => {
                        // Repeat current track - reload from stored data
                        if let Some(track_data) = self.audio_manager.current_track_data.clone() {
                            // Reload the track using the stored data
                            if let Err(e) = self.audio_manager.load_track(track_data) {
                                eprintln!("Failed to reload track for repeat: {}", e);
                            }
                        }
                        Task::none()
                    }
                    config::RepeatMode::All => {
                        // Try to play next track, or restart queue
                        if self.queue_manager.has_next() {
                            Task::done(Message::NextTrack)
                        } else if self.queue_manager.queue_length() > 0 {
                            // Queue finished - restart from beginning
                            if let Some(token_manager) = self.token_manager.clone() {
                                self.queue_manager.reset_to_beginning();
                                if let Some(first_track) =
                                    self.queue_manager.current_track().cloned()
                                {
                                    self.start_track_download(&first_track, token_manager)
                                } else {
                                    Task::none()
                                }
                            } else {
                                eprintln!("No token manager available for queue restart");
                                self.audio_manager.clear();
                                Task::none()
                            }
                        } else {
                            // Empty queue, stop playback
                            self.audio_manager.clear();
                            Task::none()
                        }
                    }
                }
            }
            _ => Task::none(),
        };

        // Combine both tasks
        Task::batch([page_task, app_task])
    }

    fn subscription(&self) -> iced::Subscription<Message> {
        let keyboard_listerer = event::listen_with(|event, status, _| match (event, status) {
            (
                Event::Keyboard(KeyPressed {
                    key: Key::Named(Named::Space),
                    ..
                }),
                Status::Ignored,
            ) => Some(Message::PlayPausePlayback),
            (
                Event::Keyboard(KeyPressed {
                    key: Key::Named(Named::ArrowRight),
                    ..
                }),
                Status::Ignored,
            ) => Some(Message::SeekForwards),
            (
                Event::Keyboard(KeyPressed {
                    key: Key::Named(Named::ArrowLeft),
                    ..
                }),
                Status::Ignored,
            ) => Some(Message::SeekBackwards),
            _ => None,
        });

        let mut subscriptions = vec![
            keyboard_listerer,
            time::every(Duration::from_millis(100)).map(|_| Message::UiTick), // More frequent for media control responsiveness
        ];

        // While the now-playing artwork or any list artwork is animating, redraw
        // every frame for a smooth fade.
        if self.artwork_anim.is_animating(Instant::now()) || self.page.is_animating() {
            subscriptions.push(window::frames().map(|_| Message::UiTick));
        }

        Subscription::batch(subscriptions)
    }

    fn view(&self) -> iced::Element<'_, Message> {
        container(column![
            widgets::get_playback_bar(
                self.artwork.clone(),
                self.artwork_anim.interpolate(0.0, 1.0, Instant::now()),
                &self.title,
                &self.user,
                self.audio_manager.track_position,
                self.audio_manager.track_duration,
                self.audio_manager.progress_bar_value,
                self.audio_manager.stream_loading,
                !self.audio_manager.is_empty() && !self.audio_manager.is_paused(),
                self.queue_manager.current_position(),
                self.queue_manager.queue_length(),
                self.waveform_peaks.clone(),
                self.comments.clone(),
                &self.settings,
            ),
            container(self.page.view())
                .padding(5)
                .width(Length::Fill)
                .height(Length::FillPortion(1)),
        ])
        // Clear the transparent titlebar region so content isn't hidden
        // behind the macOS traffic-light buttons.
        .padding(Padding::ZERO.top(28.0))
        .into()
    }
}
