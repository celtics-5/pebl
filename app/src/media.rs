
#[cfg(target_os = "windows")]
/// Decoded album-art size: covers the enlarged media tile (about 138 DIP) up to 175% display scaling.
pub const ARTWORK_PX: u32 = 256;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaState {
    pub has_session: bool,
    pub source_app: Option<std::sync::Arc<str>>,
    pub title: Option<String>,
    pub artist: Option<String>,
    pub artwork: Option<std::sync::Arc<[u8]>>,
    pub artwork_from_previous: bool,
    pub playback_status: Option<String>,
    pub can_toggle_play_pause: bool,
    pub can_skip_next: bool,
    pub can_skip_previous: bool,
    /// The player accepts a new playback position.
    pub can_seek: bool,
    pub position_secs: Option<f64>,
    pub duration_secs: Option<f64>,
}

/// Receives every media state the monitor publishes (the native build hands it to its UI thread).
pub type Sink = std::sync::Arc<dyn Fn(&MediaState) + Send + Sync>;

#[derive(Clone, Copy, Debug)]
pub enum MediaControl {
    TogglePlayPause,
    Next,
    Previous,
    /// To this many seconds into the track.
    Seek(f64),
}

/// Where the track is. A player writes a position, with the time it wrote it, only now and then; since then the track
/// has moved on for as long as it was *playing*: not through a pause, and not before the resume.
#[derive(Default)]
struct Playhead {
    /// The last (position, time written) read from the player.
    sample: Option<(f64, f64)>,
    /// Seconds played since that position.
    run: f64,
    seen: f64,
    playing: bool,
}

impl Playhead {
    /// The position now (all in seconds; `now` and `written` on one clock).
    fn position(&mut self, position: f64, written: f64, playing: bool, now: f64) -> f64 {
        if self.sample != Some((position, written)) {
            self.sample = Some((position, written));
            self.run = if playing { (now - written).max(0.0) } else { 0.0 };
        } else if self.playing {
            self.run += (now - self.seen).max(0.0);
        }
        (self.seen, self.playing) = (now, playing);
        position + self.run
    }

    /// The player accepted a seek to `position`. Some write the new one only seconds later: until then, count from here.
    fn moved_to(&mut self, position: f64, now: f64) {
        if let Some((sample, _)) = self.sample {
            (self.run, self.seen) = (position - sample, now);
        }
    }
}

/// Starts the monitor thread. `on_exit` runs if the monitor gives up.
#[cfg(target_os = "windows")]
pub fn spawn(sink: Sink, on_exit: Box<dyn FnOnce() + Send>) -> Result<std::sync::mpsc::Sender<MonitorMessage>, String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    let worker_sender = sender.clone();
    std::thread::Builder::new()
        .name("pebl-media".to_owned())
        .spawn(move || {
            windows_monitor::run(&sink, worker_sender, receiver);
            on_exit();
        })
        .map_err(|error| format!("Could not start media monitor: {error}"))?;
    Ok(sender)
}

/// Sends a control to the monitor and waits (up to 4 s) for the player's answer.
pub fn control_blocking(sender: &std::sync::mpsc::Sender<MonitorMessage>, control: MediaControl) -> Result<bool, String> {
    let (reply, answer) = std::sync::mpsc::channel();
    sender
        .send(MonitorMessage::Control { control, reply })
        .map_err(|_| "Media monitor is unavailable".to_owned())?;
    answer
        .recv_timeout(std::time::Duration::from_secs(4))
        .map_err(|_| "Media control timed out".to_owned())?
}

#[derive(Debug)]
pub enum MonitorMessage {
    Refresh,
    Artwork(bool),
    /// Only the timeline (position/length) or the playback status changed.
    Timeline,
    /// Publish the player's state even if it looks unchanged (the page showed something it asked for).
    Resync,
    Control {
        control: MediaControl,
        reply: std::sync::mpsc::Sender<Result<bool, String>>,
    },
}

#[cfg(target_os = "windows")]
mod windows_monitor {
    use super::{MediaState, MonitorMessage, Playhead, Sink};
    use std::{
        sync::mpsc::{Receiver, Sender},
        time::Instant,
    };
    use windows::{
        Foundation::TypedEventHandler,
        Media::Control::{
            CurrentSessionChangedEventArgs, GlobalSystemMediaTransportControlsSession,
            GlobalSystemMediaTransportControlsSessionManager,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus,
            MediaPropertiesChangedEventArgs, PlaybackInfoChangedEventArgs,
            SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
        },
        Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize},
    };

    fn artwork(properties: &windows::Media::Control::GlobalSystemMediaTransportControlsSessionMediaProperties) -> Option<std::sync::Arc<[u8]>> {
        use windows::Graphics::Imaging::{
            BitmapAlphaMode, BitmapBounds, BitmapDecoder, BitmapInterpolationMode, BitmapPixelFormat,
            BitmapTransform, ColorManagementMode, ExifOrientationMode,
        };
        let stream = properties.Thumbnail().ok()?.OpenReadAsync().ok()?.join().ok()?;
        if stream.Size().ok()? > 8 * 1024 * 1024 {
            return None;
        }
        let decoder = BitmapDecoder::CreateAsync(&stream).ok()?.join().ok()?;
        let (w, h) = (decoder.PixelWidth().ok()?, decoder.PixelHeight().ok()?);
        let shortest = w.min(h);
        if shortest == 0 || w.max(h) > 4096 {
            return None;
        }
        let (w, h) = (w * super::ARTWORK_PX / shortest, h * super::ARTWORK_PX / shortest);
        let size = super::ARTWORK_PX;
        let transform = BitmapTransform::new().ok()?;
        transform.SetScaledWidth(w).ok()?;
        transform.SetScaledHeight(h).ok()?;
        transform.SetInterpolationMode(BitmapInterpolationMode::Fant).ok()?;
        transform.SetBounds(BitmapBounds { X: (w - size) / 2, Y: (h - size) / 2, Width: size, Height: size }).ok()?;
        let mut pixels = decoder.GetPixelDataTransformedAsync(
            BitmapPixelFormat::Bgra8, BitmapAlphaMode::Premultiplied, &transform,
            ExifOrientationMode::IgnoreExifOrientation, ColorManagementMode::DoNotColorManage,
        ).ok()?.join().ok()?.DetachPixelData().ok()?;
        if pixels.len() != (size * size * 4) as usize {
            return None;
        }
        // Opaque, shown as it is.
        for pixel in pixels.chunks_exact_mut(4) {
            pixel[3] = 255;
        }
        Some(std::sync::Arc::from(&pixels[..]))
    }

    pub fn run(app: &Sink, sender: Sender<MonitorMessage>, receiver: Receiver<MonitorMessage>) {
        if unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_err() {
            emit_unavailable(app);
            return;
        }

        // The media service can be unavailable for a while (login, restarts): keep reconnecting, backing off to 30 s.
        let mut wait = 2;
        while monitor_loop(app, &sender, &receiver).is_err() {
            emit_unavailable(app);
            std::thread::sleep(std::time::Duration::from_secs(wait));
            wait = (wait * 2).min(30);
        }
        unsafe { RoUninitialize() };
    }

    type Session = GlobalSystemMediaTransportControlsSession;
    type SessionManager = GlobalSystemMediaTransportControlsSessionManager;

    /// A WinRT handler that just queues a refresh (`timeline`: only the position/length may have changed).
    fn notify<S, A>(sender: &Sender<MonitorMessage>, timeline: bool) -> TypedEventHandler<S, A>
    where
        S: windows::core::RuntimeType + 'static,
        A: windows::core::RuntimeType + 'static,
    {
        let sender = sender.clone();
        TypedEventHandler::new(move |_, _| {
            let _ = sender.send(if timeline { MonitorMessage::Timeline } else { MonitorMessage::Refresh });
            Ok(())
        })
    }

    /// The current session, its three event registrations, and the state last sent to the page (with when).
    struct Watch {
        session: Option<Session>,
        source_app: Option<std::sync::Arc<str>>,
        /// MediaPropertiesChanged, PlaybackInfoChanged, TimelinePropertiesChanged.
        tokens: [Option<i64>; 3],
        last: Option<(MediaState, Instant)>,
        playhead: Playhead,
        want_artwork: bool,
        previous_at: Option<Instant>,
        /// The current track's decoded cover, kept while the island is closed so reopening doesn't decode it again
        /// (256 KB). Dropped whenever the properties are read without decoding (the track or its cover may have changed).
        art: Option<std::sync::Arc<[u8]>>,
    }

    impl Watch {
        fn unwatch(&mut self) {
            let [properties, playback, timeline] = std::mem::take(&mut self.tokens);
            if let Some(session) = &self.session {
                let _ = properties.map(|token| session.RemoveMediaPropertiesChanged(token));
                let _ = playback.map(|token| session.RemovePlaybackInfoChanged(token));
                let _ = timeline.map(|token| session.RemoveTimelinePropertiesChanged(token));
            }
        }

        fn watch(&mut self, session: Option<Session>, sender: &Sender<MonitorMessage>) {
            self.unwatch();
            self.session = session;
            self.source_app = self.session.as_ref().and_then(|session| {
                let id = session.SourceAppUserModelId().ok()?;
                (!id.is_empty()).then(|| std::sync::Arc::from(id.to_string()))
            });
            self.previous_at = None;
            self.playhead = Playhead::default();
            if let Some(session) = &self.session {
                self.tokens = [
                    session.MediaPropertiesChanged(&notify::<Session, MediaPropertiesChangedEventArgs>(sender, false)).ok(),
                    // Light: a pause or resume shows without waiting for the (slow) title and artist read.
                    session.PlaybackInfoChanged(&notify::<Session, PlaybackInfoChangedEventArgs>(sender, true)).ok(),
                    session.TimelinePropertiesChanged(&notify::<Session, TimelinePropertiesChangedEventArgs>(sender, true)).ok(),
                ];
            }
        }
    }

    fn monitor_loop(
        app: &Sink,
        sender: &Sender<MonitorMessage>,
        receiver: &Receiver<MonitorMessage>,
    ) -> windows::core::Result<()> {
        let manager = SessionManager::RequestAsync()?.join()?;
        let current_token = manager.CurrentSessionChanged(&notify::<SessionManager, CurrentSessionChangedEventArgs>(sender, false))?;
        let sessions_token = manager.SessionsChanged(&notify::<SessionManager, SessionsChangedEventArgs>(sender, false))?;
        let mut watch = Watch { session: None, source_app: None, tokens: [None; 3], last: None, playhead: Playhead::default(), want_artwork: false, previous_at: None, art: None };

        // A session closing mid-refresh makes individual WinRT calls fail; that must not end monitoring,
        // so refresh errors are ignored and the next media event simply refreshes again.
        let _ = refresh(app, sender, &manager, &mut watch, true, false);

        let mut queued = None;
        loop {
            let Some(message) = queued.take().or_else(|| receiver.recv().ok()) else { break };
            match message {
                MonitorMessage::Refresh | MonitorMessage::Timeline => {
                    // Players fire these in bursts: fold everything already queued into one refresh.
                    let mut full = matches!(message, MonitorMessage::Refresh);
                    while let Ok(next) = receiver.try_recv() {
                        match next {
                            MonitorMessage::Refresh => full = true,
                            MonitorMessage::Timeline => {}
                            other => {
                                queued = Some(other);
                                break;
                            }
                        }
                    }
                    // Status and position first: they are instant, the properties can take the player a while.
                    if full && watch.last.is_some() {
                        let _ = refresh(app, sender, &manager, &mut watch, false, true);
                    }
                    let _ = refresh(app, sender, &manager, &mut watch, full, false);
                }
                MonitorMessage::Artwork(wanted) => {
                    watch.want_artwork = wanted;
                    if !wanted {
                        watch.previous_at = None;
                    }
                    // A cover still kept for this track needs no fresh read.
                    let full = wanted && watch.art.is_none();
                    let _ = refresh(app, sender, &manager, &mut watch, full, false);
                }
                MonitorMessage::Resync => {
                    watch.last = None;
                    let _ = refresh(app, sender, &manager, &mut watch, true, false);
                }
                MonitorMessage::Control { control, reply } => {
                    let result = match watch.session.as_ref() {
                        Some(session) => perform_control(session, control),
                        None => Err("No active media session".to_owned()),
                    };
                    let succeeded = result.as_ref().is_ok_and(|success| *success);
                    let _ = reply.send(result);
                    if succeeded {
                        if let super::MediaControl::Seek(secs) = control {
                            watch.playhead.moved_to(secs, unix_secs());
                        }
                        // A skip brings a new title with it.
                        let skip = matches!(control, super::MediaControl::Next | super::MediaControl::Previous);
                        if skip {
                            watch.previous_at = (watch.want_artwork && matches!(control, super::MediaControl::Previous)).then(Instant::now);
                        }
                        let _ = sender.send(if skip { MonitorMessage::Refresh } else { MonitorMessage::Timeline });
                    }
                }
            }
        }

        watch.unwatch();
        let _ = manager.RemoveCurrentSessionChanged(current_token);
        let _ = manager.RemoveSessionsChanged(sessions_token);
        Ok(())
    }

    /// `full`: re-read title/artist too. A timeline-only notification reuses the last ones instead of waiting on
    /// the blocking properties call (they only change with MediaPropertiesChanged or a new session).
    /// `quick`: the pass ahead of a full one; it says nothing if the track may have changed (title and time go together).
    fn refresh(
        app: &Sink,
        sender: &Sender<MonitorMessage>,
        manager: &SessionManager,
        watch: &mut Watch,
        full: bool,
        quick: bool,
    ) -> windows::core::Result<()> {
        let latest = manager.GetCurrentSession().ok();
        if quick && latest != watch.session {
            return Ok(());
        }
        let full = full || latest != watch.session;
        if latest != watch.session {
            watch.watch(latest, sender);
        }

        let mut state = match watch.session.as_ref() {
            Some(session) => {
                let cached = watch.last.as_ref().filter(|_| !full).map(|(last, _)| (
                    last.title.clone(), last.artist.clone(),
                    if watch.want_artwork { last.artwork.clone().or_else(|| watch.art.clone()) } else { None },
                ));
                let read = cached.is_none();
                let (title, artist, artwork) = cached.unwrap_or_else(|| {
                    let properties = session.TryGetMediaPropertiesAsync().ok().and_then(|operation| operation.join().ok());
                    let text = |value: windows::core::Result<windows::core::HSTRING>| {
                        value.ok().map(|value| value.to_string()).filter(|value| !value.is_empty())
                    };
                    (
                        properties.as_ref().and_then(|properties| text(properties.Title())),
                        properties.as_ref().and_then(|properties| text(properties.Artist())),
                        if watch.want_artwork { properties.as_ref().and_then(artwork) } else { None },
                    )
                });
                if artwork.is_some() {
                    watch.art = artwork.clone();
                } else if read {
                    watch.art = None;
                }
                let playback = session.GetPlaybackInfo().ok();
                let playback_controls = playback.as_ref().and_then(|info| info.Controls().ok());
                let status = playback.as_ref().and_then(|info| info.PlaybackStatus().ok());
                let playing = status == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
                let control = |flag: fn(&windows::Media::Control::GlobalSystemMediaTransportControlsSessionPlaybackControls) -> windows::core::Result<bool>| {
                    playback_controls.as_ref().and_then(|controls| flag(controls).ok()).unwrap_or(false)
                };
                let (position_secs, duration_secs) = timeline(session, playing, &mut watch.playhead);
                MediaState {
                    position_secs,
                    duration_secs,
                    has_session: true,
                    source_app: watch.source_app.clone(),
                    title,
                    artist,
                    artwork,
                    artwork_from_previous: false,
                    playback_status: status.map(playback_status_name).map(str::to_owned),
                    can_toggle_play_pause: control(|c| c.IsPlayPauseToggleEnabled()) || control(|c| c.IsPlayEnabled()) || control(|c| c.IsPauseEnabled()),
                    can_skip_next: control(|c| c.IsNextEnabled()),
                    can_skip_previous: control(|c| c.IsPreviousEnabled()),
                    can_seek: control(|c| c.IsPlaybackPositionEnabled()),
                }
            }
            None => {
                watch.art = None;
                MediaState::default()
            }
        };

        // Another length is another track: its title is still to be read.
        if quick && watch.last.as_ref().is_some_and(|(last, _)| last.duration_secs != state.duration_secs) {
            return Ok(());
        }

        if let Some((last, _)) = &watch.last {
            let cover_changed = state.artwork != last.artwork;
            let track_changed = full && (state.title != last.title || state.artist != last.artist || state.duration_secs != last.duration_secs);
            state.artwork_from_previous = if cover_changed {
                state.artwork.is_some() && watch.previous_at.is_some_and(|at| at.elapsed().as_secs_f32() < 2.0)
            } else {
                last.artwork_from_previous
            };
            if cover_changed || track_changed {
                watch.previous_at = None;
            }
        }

        // The page advances the position itself while playing, so a state that differs only by a position the page
        // already shows (within 1 s) is not worth waking it for. A seek or a stall still gets through.
        if let Some((last, sent)) = &watch.last {
            let expected = last.position_secs.map(|position| {
                position + if last.playback_status.as_deref() == Some("Playing") { sent.elapsed().as_secs_f64() } else { 0.0 }
            });
            let drift = match (expected, state.position_secs) {
                (Some(expected), Some(position)) => (expected - position).abs(),
                (None, None) => 0.0,
                _ => f64::INFINITY,
            };
            if drift < 1.0 && (MediaState { position_secs: last.position_secs, ..state.clone() }) == *last {
                return Ok(());
            }
        }
        app(&state);
        watch.last = Some((state, Instant::now()));
        Ok(())
    }

    fn unix_secs() -> f64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |now| now.as_secs_f64())
    }

    /// Position (carried forward to now) and length, in seconds.
    fn timeline(
        session: &GlobalSystemMediaTransportControlsSession,
        playing: bool,
        playhead: &mut Playhead,
    ) -> (Option<f64>, Option<f64>) {
        let Ok(info) = session.GetTimelineProperties() else {
            return (None, None);
        };
        let ticks = |value: Option<i64>| value.unwrap_or(0) as f64 / 1e7;
        let start = ticks(info.StartTime().ok().map(|t| t.Duration));
        let end = ticks(info.EndTime().ok().map(|t| t.Duration));
        let position = ticks(info.Position().ok().map(|t| t.Duration)) - start;
        let duration = end - start;
        if duration <= 0.0 {
            return (None, None);
        }
        // LastUpdatedTime counts from 1601; shift to the Unix epoch to compare with now.
        let written = ticks(info.LastUpdatedTime().ok().map(|t| t.UniversalTime)) - 11_644_473_600.0;
        let position = playhead.position(position, written, playing, unix_secs());
        (Some(position.clamp(0.0, duration)), Some(duration))
    }

    fn playback_status_name(
        status: GlobalSystemMediaTransportControlsSessionPlaybackStatus,
    ) -> &'static str {
        match status {
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Closed => "Closed",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Opened => "Opened",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Changing => "Changing",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped => "Stopped",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing => "Playing",
            GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused => "Paused",
            _ => "Unknown",
        }
    }

    fn perform_control(
        session: &GlobalSystemMediaTransportControlsSession,
        control: super::MediaControl,
    ) -> Result<bool, String> {
        let operation = match control {
            super::MediaControl::TogglePlayPause => session.TryTogglePlayPauseAsync(),
            super::MediaControl::Next => session.TrySkipNextAsync(),
            super::MediaControl::Previous => session.TrySkipPreviousAsync(),
            super::MediaControl::Seek(secs) => {
                // The player counts from its timeline's start.
                let start = session.GetTimelineProperties().and_then(|info| info.StartTime()).map_or(0, |start| start.Duration);
                session.TryChangePlaybackPositionAsync(start + (secs * 1e7) as i64)
            }
        }
        .map_err(|error| error.to_string())?;
        operation.join().map_err(|error| error.to_string())
    }

    fn emit_unavailable(app: &Sink) {
        app(&MediaState::default());
    }
}

#[cfg(test)]
mod tests {
    use super::Playhead;

    /// Against the real media service: start `tools\\test-player.ps1` first. Pauses, resumes and seeks it, printing what
    /// the monitor publishes. Sends nothing unless the test player is the current session.
    #[cfg(target_os = "windows")]
    #[test]
    #[ignore]
    fn live_test_player() {
        use super::{MediaControl::*, MediaState, control_blocking, spawn};
        use std::{sync::mpsc::channel, time::{Duration, Instant}};
        let (tx, rx) = channel();
        let sender = spawn(std::sync::Arc::new(move |s: &MediaState| { let _ = tx.send((Instant::now(), s.clone())); }), Box::new(|| {})).unwrap();
        let mut last = MediaState::default();
        let ours = |s: &MediaState| s.title.as_deref().is_some_and(|t| t.starts_with("PEBL-TEST"));
        while !ours(&last) {
            last = rx.recv_timeout(Duration::from_secs(10)).expect("the test player is not the current session").1;
        }
        println!("start {:?} {:.2?} seek allowed {}", last.playback_status, last.position_secs, last.can_seek);
        for control in [TogglePlayPause, TogglePlayPause, Seek(100.0), TogglePlayPause, Seek(30.0), TogglePlayPause] {
            std::thread::sleep(Duration::from_secs(3));
            while let Ok((_, s)) = rx.try_recv() {
                last = s;
            }
            assert!(ours(&last), "another session took over: nothing sent");
            let t0 = Instant::now();
            println!("{control:?}: accepted {:?} after {} ms", control_blocking(&sender, control), t0.elapsed().as_millis());
            while let Ok((at, s)) = rx.recv_timeout(Duration::from_millis(1500)) {
                println!("   +{} ms {:?} at {:.2?}", at.duration_since(t0).as_millis(), s.playback_status, s.position_secs);
                last = s;
            }
            if let Seek(_) = control {
                // What the island asks for two seconds after a click.
                sender.send(super::MonitorMessage::Resync).unwrap();
                last = rx.recv_timeout(Duration::from_secs(2)).expect("no resync").1;
                println!("   resync {:?} at {:.2?}", last.playback_status, last.position_secs);
            }
        }
    }

    #[test]
    fn the_track_moves_only_while_it_plays() {
        let mut p = Playhead::default();
        // Written 2 s ago at 10 s, playing.
        assert_eq!(p.position(10.0, 98.0, true, 100.0), 12.0);
        assert_eq!(p.position(10.0, 98.0, true, 103.0), 15.0);
        // Paused 1 s later with nothing new written: it stops where it got to, not back at 10.
        assert_eq!(p.position(10.0, 98.0, false, 104.0), 16.0);
        assert_eq!(p.position(10.0, 98.0, false, 160.0), 16.0);
        // Resumed with the old position still there: the minute paused doesn't count.
        assert_eq!(p.position(10.0, 98.0, true, 164.0), 16.0);
        assert_eq!(p.position(10.0, 98.0, true, 166.0), 18.0);
        // A seek (a new sample) wins, playing or paused.
        assert_eq!(p.position(50.0, 166.0, true, 166.5), 50.5);
        assert_eq!(p.position(5.0, 170.0, false, 171.0), 5.0);
        // A seek the player hasn't written yet: counted from the new place, then the player's word.
        p.moved_to(40.0, 172.0);
        assert_eq!(p.position(5.0, 170.0, false, 173.0), 40.0);
        assert_eq!(p.position(5.0, 170.0, true, 174.0), 40.0);
        assert_eq!(p.position(5.0, 170.0, true, 176.0), 42.0);
        assert_eq!(p.position(41.0, 176.0, true, 176.5), 41.5);
    }
}
