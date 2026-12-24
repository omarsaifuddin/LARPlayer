//! macOS owns media-key routing. Callbacks only enqueue work for GPUI's foreground thread.
use crate::provider::{Track, TrackId};
use block2::RcBlock;
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use objc2_media_player::*;
use std::{
    ptr::NonNull,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{self, UnboundedReceiver};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    Play,
    Pause,
    Toggle,
    Stop,
    Previous,
    Next,
    Seek(Duration),
}

struct Published {
    id: TrackId,
    playing: bool,
    position: Duration,
    at: Instant,
}

impl Published {
    fn expected(&self) -> Duration {
        if self.playing {
            self.position.saturating_add(self.at.elapsed())
        } else {
            self.position
        }
    }
}

pub struct Controls {
    targets: Vec<(Retained<MPRemoteCommand>, Retained<AnyObject>)>,
    center: Retained<MPNowPlayingInfoCenter>,
    published: Option<Published>,
}

impl Controls {
    pub fn new() -> (Self, UnboundedReceiver<Command>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let mut targets = Vec::new();
        // SAFETY: Created on GPUI's main thread. MediaPlayer copies the blocks,
        // which capture only a thread-safe sender and a copyable command.
        unsafe {
            let remote = MPRemoteCommandCenter::sharedCommandCenter();
            for (command, action) in [
                (remote.playCommand(), Command::Play),
                (remote.pauseCommand(), Command::Pause),
                (remote.togglePlayPauseCommand(), Command::Toggle),
                (remote.stopCommand(), Command::Stop),
                (remote.previousTrackCommand(), Command::Previous),
                (remote.nextTrackCommand(), Command::Next),
                (
                    remote.changePlaybackPositionCommand().into_super(),
                    Command::Seek(Duration::ZERO),
                ),
            ] {
                let tx = tx.clone();
                let handler = RcBlock::new(move |event: NonNull<MPRemoteCommandEvent>| {
                    let action = if matches!(action, Command::Seek(_)) {
                        // The event is borrowed for this callback only.
                        let Some(seek) = event
                            .as_ref()
                            .downcast_ref::<MPChangePlaybackPositionCommandEvent>()
                        else {
                            return MPRemoteCommandHandlerStatus::CommandFailed;
                        };
                        let Ok(pos) = Duration::try_from_secs_f64(seek.positionTime()) else {
                            return MPRemoteCommandHandlerStatus::CommandFailed;
                        };
                        Command::Seek(pos)
                    } else {
                        action
                    };
                    if tx.send(action).is_ok() {
                        MPRemoteCommandHandlerStatus::Success
                    } else {
                        MPRemoteCommandHandlerStatus::CommandFailed
                    }
                });
                let token = command.addTargetWithHandler(&handler);
                command.setEnabled(true);
                targets.push((command, token));
            }
            (
                Self {
                    targets,
                    center: MPNowPlayingInfoCenter::defaultCenter(),
                    published: None,
                },
                rx,
            )
        }
    }

    pub fn update(&mut self, track: Option<&Track>, position: Duration, playing: bool) {
        let Some(track) = track else {
            self.clear();
            return;
        };
        // macOS extrapolates elapsed time from the rate. Only publish transitions
        // and discontinuities, so a paused player doesn't reclaim Now Playing.
        if let Some(old) = &self.published {
            if old.id == track.id
                && old.playing == playing
                && old.expected().abs_diff(position) < Duration::from_millis(500)
            {
                return;
            }
        } else if !playing {
            return;
        }
        let title = NSString::from_str(&track.title);
        let artist = NSString::from_str(&track.artist);
        let album = NSString::from_str(&track.album);
        let duration = NSNumber::new_f64(track.duration as f64);
        let elapsed = NSNumber::new_f64(position.as_secs_f64());
        let rate = NSNumber::new_f64(if playing { 1. } else { 0. });
        // SAFETY: Framework constants are immutable NSString keys. Values match
        // the declared property types and the dictionary retains its contents.
        unsafe {
            let info = NSDictionary::<NSString, AnyObject>::from_slices(
                &[
                    MPMediaItemPropertyTitle,
                    MPMediaItemPropertyArtist,
                    MPMediaItemPropertyAlbumTitle,
                    MPMediaItemPropertyPlaybackDuration,
                    MPNowPlayingInfoPropertyElapsedPlaybackTime,
                    MPNowPlayingInfoPropertyPlaybackRate,
                ],
                &[&title, &artist, &album, &duration, &elapsed, &rate],
            );
            self.center.setNowPlayingInfo(Some(&info));
            self.center.setPlaybackState(if playing {
                MPNowPlayingPlaybackState::Playing
            } else {
                MPNowPlayingPlaybackState::Paused
            });
        }
        self.published = Some(Published {
            id: track.id.clone(),
            playing,
            position,
            at: Instant::now(),
        });
    }
    fn clear(&mut self) {
        if self.published.take().is_some() {
            // SAFETY: Clear our process's entry on the same thread that published it.
            unsafe {
                self.center
                    .setPlaybackState(MPNowPlayingPlaybackState::Stopped);
                self.center.setNowPlayingInfo(None);
            }
        }
    }
}
impl Drop for Controls {
    fn drop(&mut self) {
        self.clear();
        for (command, token) in &self.targets {
            // SAFETY: Each retained token belongs to this exact command.
            unsafe {
                command.removeTarget(Some(token));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_transport_and_releases_callbacks() {
        objc2::rc::autoreleasepool(|_| {
            let (controls, mut rx) = Controls::new();
            assert_eq!(controls.targets.len(), 7);
            for (command, _) in &controls.targets {
                // SAFETY: These commands are retained for the lifetime of controls.
                assert!(unsafe { command.isEnabled() });
            }
            drop(controls);
            assert!(rx.try_recv().is_err());
        });
    }
}
