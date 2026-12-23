//! Windows Dolby handoff. The engine keeps one stereo clock and visualizer
//! through Media Foundation, encoded WASAPI and a return to the mixer.
use super::*;
use crate::native_atmos::{Route, Session, Source};
use wasapi::EncodedEnd;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Playing {
    generation: u64,
    source: u64,
    route: Route,
}

impl AudioStatus {
    pub fn windows_route(&self, generation: u64, source: Option<u64>) -> Option<Route> {
        let source = source?;
        self.windows_dolby.lock().unwrap()
            .filter(|p| p.generation == generation && p.source == source)
            .map(|p| p.route)
    }

    fn publish_route(&self, next: Option<Playing>) -> bool {
        let mut current = self.windows_dolby.lock().unwrap();
        let changed = *current != next;
        if changed {
            *current = next;
        }
        let native = next.is_some();
        let native_changed = self.native_dolby.swap(native, Ordering::Release) != native;
        changed || native_changed
    }

    // While the owning worker has not confirmed teardown, never clear the
    // previous route or publish a replacement for it. A route that still
    // belongs to the current song stays visible; a stale route for another
    // song remains stored but stops suppressing the new song's stereo meter.
    fn publish_pending_route(&self, retiring: Option<Playing>) -> bool {
        if let Some(playing) = retiring {
            return self.publish_route(Some(playing));
        }
        self.native_dolby.swap(false, Ordering::Release)
    }
}

impl Output {
    pub(super) fn encoded(&self) -> bool {
        self.exclusive.as_ref().is_some_and(|s| s.encoded.is_some())
    }

    pub(super) fn drained(&self, current: u64, shared: Option<&Shared>) -> bool {
        let Some(stream) = &self.exclusive else { return false };
        let Some(song) = shared.and_then(|s| s.native.as_ref()) else { return false };
        current != 0 && stream.encoded_end() == Some(EncodedEnd::Drained(current))
            && stream.encoded.as_ref().is_some_and(|s| Arc::ptr_eq(s, song))
    }

    // Keep the staged buffer in the backend. Appending the successor to
    // rodio would start it on PCM before the next renderer takes over.
    pub(super) fn defer_to_renderer(&self, status: &AudioStatus, current: Option<&Shared>, next: &Shared) -> bool {
        if status.windows_native_pending() {
            return true;
        }
        if self.sink.is_some() {
            return current.and_then(|s| s.native.as_ref()).is_some_and(|s| s.active.load(Ordering::Acquire));
        }
        self.exclusive.as_ref().is_some_and(|s| s.encoded.is_some()
            || (s.info.display_audio && status.receiver_route(self.device.as_deref())
                && status.bit_perfect() && status.volume_locked()
                && next.native.as_ref().is_some_and(|song| song.can_bitstream())))
    }

    fn open_ddplus(&mut self, tx: Sender<AudioCmd>, status: &Arc<AudioStatus>, song: &Arc<Source>,
                   position: &Arc<AtomicU64>) -> anyhow::Result<()> {
        let id = self.device.clone().ok_or_else(|| anyhow::anyhow!("no selected display endpoint"))?;
        let mixer = self.take_source().ok_or_else(|| anyhow::anyhow!("mixer unavailable"))?;
        let bridge = Bridge::new(mixer, self.slot.clone(), status);
        let stream = wasapi::passthrough(id, song.clone(), position.clone(), bridge, status.clone(), self.reporter(tx))?;
        status.latency_ms.store(stream.info.buffer_ms, Ordering::Relaxed);
        self.exclusive = Some(stream);
        Ok(())
    }
}

/// A format change can open a new WASAPI/ASIO mixer before the backend
/// accepts the upgrade. Keep the old mixer (including its exact queue) alive
/// until the listener's seek and quality revisions have been rechecked.
pub(super) struct PreviousMixer {
    mixer: Mixer,
    slot: SourceSlot<MixerSource>,
    rate: u32,
    channels: u16,
    track: TrackSpec,
    notice: Option<String>,
    fallback_reason: Option<String>,
}

impl PreviousMixer {
    pub(super) fn save(output: &Output) -> Self {
        Self {
            mixer: output.mixer.clone(), slot: output.slot.clone(),
            rate: output.mixer_rate, channels: output.mixer_channels,
            track: TrackSpec {
                rate: output.want_rate, channels: output.want_channels, bits: output.want_bits,
                lossless: output.want_lossless, atmos: output.want_atmos, downmixed: output.want_downmixed,
            },
            notice: output.notice.clone(), fallback_reason: output.fallback_reason.clone(),
        }
    }

    pub(super) fn restore(self, output: &mut Output) {
        output.close();
        output.mixer = self.mixer;
        output.slot = self.slot;
        output.mixer_rate = self.rate;
        output.mixer_channels = self.channels;
        output.set_track_format(self.track);
        // A fallback notice from the speculative open belongs to the rejected stream.
        output.notice = self.notice;
        output.fallback_reason = self.fallback_reason;
    }
}

// An exclusive reopen can land on Shared. Keep that bridge muted until
// both the saved slider and the song's normalization apply again.
#[allow(clippy::too_many_arguments)]
pub(super) fn reopen_pcm(output: &mut Output, tx: Sender<AudioCmd>, status: &AudioStatus, player: &Player,
              fading: &[Fading], sleep_vol: f32, shared: Option<&Shared>, norm: &AtomicU32, queued: Option<&Queued>) {
    status.master_muted.store(true, Ordering::Release);
    output.open(tx, status);
    sync_norm_gains(status, shared, norm, queued, fading);
    sync_players_volume(player, fading, status, output, sleep_vol);
}

fn ddplus_transport(shared: &Arc<Shared>, status: &AudioStatus, raw: Duration, from: Duration)
    -> anyhow::Result<(tempo::Tempo<TrackDecoder>, Arc<AtomicU64>)>
{
    // The feeder has already pulled the discarded ring. Rebuild the
    // memory-backed downmix at the burst containing the last heard sample.
    // A partially filled ring can't take us back past the last seek.
    let heard = raw.saturating_sub(status.latency()).max(from);
    let at = Duration::from_millis(heard.as_millis() as u64 / 32 * 32);
    let mut decoder = stream::decoder(shared.clone(), true)?;
    rodio::Source::try_seek(&mut decoder, at).map_err(|e| anyhow::anyhow!("{e}"))?;
    let clock = Arc::new(AtomicU64::new(0));
    Ok((tempo::Tempo::new(decoder, status.speed.clone(), at, clock.clone()), clock))
}

fn ddplus_player(mixer: &Mixer, song: impl rodio::Source + Send + 'static) -> Player {
    // Connecting an empty queue makes rodio treat its first 512 stereo
    // samples as mono. Prime it before the mixer reads the channel count.
    let (player, queue) = Player::new();
    player.append(song);
    mixer.add(queue);
    player
}

#[derive(Default)]
pub(super) struct Playback {
    native: Session,
    pub(super) pcm_from: Duration,
    failed_ddplus: Option<(u64, u64)>,
    drained_output: Option<u64>,
}

impl Playback {
    pub(super) fn ended(&mut self, output: &mut Output, status: &AudioStatus, current: u64,
                        shared: Option<&Shared>, player: &mut Player) -> bool {
        if output.encoded() {
            // One more pull would discover rodio's EOF, but could also start a
            // queued song. The worker already saw the last data buffer return.
            if !output.drained(current, shared) || status.wanted_gen.load(Ordering::Acquire) != current {
                return false;
            }
            output.close();
            status.receiver_override.store(false, Ordering::Release);
            self.drained_output = Some(output.generation);
            clear(player, output);
            return true;
        }
        if !player.empty() { return false; }
        let Some(shared) = shared.filter(|s| s.native.is_some()) else { return true };
        if output.seeking { return false; }
        let natural = !player.is_paused() && output.sink.is_some() && !output.lost.load(Ordering::Acquire)
            && status.wanted_gen.load(Ordering::Acquire) == current && shared.error().is_none();
        !(natural && shared.native.as_ref().is_some_and(|song| self.native.draining(song, output.generation)))
    }

    // Recheck the endpoint before trying the next DD+ song directly. The
    // normal sync path still checks gain, effects and the negotiated format.
    pub(super) fn start(&mut self, output: &mut Output, status: &AudioStatus, track: TrackSpec, shared: &Shared, at: Duration) -> bool {
        let direct = self.drained_output == Some(output.generation) && !output.is_open()
            && output.mode == OutputMode::WasapiExclusive && matches!(output.destination, Destination::Local(_))
            && output.device.is_some() && shared.native.as_ref().is_some_and(|s| s.can_bitstream())
            && !output.default_changed();
        self.reset_for(status);
        if output.encoded() { output.close(); }
        self.pcm_from = at;
        if direct {
            output.set_track_format(track);
            self.drained_output = Some(output.generation);
        }
        direct
    }

    pub(super) fn reset(&mut self) {
        self.native.stop();
        self.failed_ddplus = None;
        self.drained_output = None;
    }

    pub(super) fn reset_for(&mut self, status: &AudioStatus) {
        self.reset();
        self.publish_pending(status);
    }

    // Mirror the native session's pending teardown into the engine so a new
    // mixer stays muted and passthrough stays blocked until confirmation.
    fn publish_pending(&mut self, status: &AudioStatus) -> bool {
        self.native.prune_pending();
        let pending = self.native.pending();
        if pending {
            status.set_windows_native_pending(true);
            status.master_muted.store(true, Ordering::Release);
        }
        // Clearing a true flag needs the player/fading state to restore the
        // saved gain, so sync() performs that transition.
        pending
    }

    pub(super) fn failed_on(&mut self, source: u64, output: u64) {
        self.failed_ddplus = Some((source, output));
    }

    fn passthrough_allowed(&self, source: u64, output: u64, encoded: bool, staged: bool) -> bool {
        // A retiring native graph may still be audible on its old endpoint.
        if self.native.pending() { return false; }
        // Keep draining an encoded song while its successor waits. Rebuilding a
        // PCM player to *enter* passthrough would orphan the queued source.
        encoded || (!staged && self.failed_ddplus != Some((source, output)))
    }

    // The route a retiring worker claimed stays attached to its own song and
    // generation until teardown; it never labels the replacement song.
    fn retiring_playing(&self, current: u64, current_source: Option<u64>) -> Option<Playing> {
        let (id, route) = self.native.retiring_route()?;
        (current != 0 && current_source == Some(id))
            .then_some(Playing { generation: current, source: id, route })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn sync(&mut self, output: &mut Output, status: &Arc<AudioStatus>, tx: &Sender<AudioCmd>,
        current: u64, shared: Option<&Arc<Shared>>, player: &mut Player, song_ms: &mut Arc<AtomicU64>,
        norm: &Arc<AtomicU32>, fade_out: &Arc<AtomicU32>, fading: &[Fading], queued: Option<&Queued>,
        sleep_vol: f32, sleeping: bool, settling: bool, length: Option<Duration>) -> bool
    {
        let position = |ms: &AtomicU64| Duration::from_millis(ms.load(Ordering::Relaxed));
        self.native.prune_pending();
        let current_native = shared.and_then(|s| s.native.as_ref());
        let mut native_pending = self.native.pending();
        if !native_pending && self.native.busy(current_native, output.generation) {
            // A worker for another source/device generation must be retired
            // before this tick can open a replacement output.
            self.native.stop();
            native_pending = self.native.pending();
        }
        let was_pending = status.windows_native_pending();
        let mut changed = native_pending != was_pending;
        if native_pending != was_pending {
            status.set_windows_native_pending(native_pending);
        }
        if native_pending {
            status.master_muted.store(true, Ordering::Release);
        } else if changed {
            // The owning worker confirmed teardown; restore the mixer's gain.
            sync_players_volume(player, fading, status, output, sleep_vol);
        }
        let native_blocks = native_pending
            || self.native.busy(current_native, output.generation);
        let source = current_native.filter(|song| {
            // The mixer's queue can empty a tick before the renderer signals its end.
            current != 0 && !player.is_paused() && !status.hushed.load(Ordering::Relaxed)
                && (!player.empty() || output.encoded() || song.active.load(Ordering::Acquire))
                && output.remote.is_none() && matches!(output.destination, Destination::Local(_))
                && !output.seeking && fading.is_empty() && fade_out.load(Ordering::Relaxed) == 0
                && !status.meter_ramping.load(Ordering::Relaxed)
                && !queued.is_some_and(|q| q.phase.load(Ordering::Acquire) == STARTED)
        });
        let at = position(song_ms).saturating_sub(status.latency());
        let level = || f32::from_bits(status.active_norm.load(Ordering::Relaxed))
            * (1.0 - f32::from_bits(status.faded.load(Ordering::Relaxed)));
        // A receiver the listener explicitly opted in may take the exclusive
        // bitstream from shared PCM, but only with the slider already at unity
        // and no effects, mixing, fade or mute. Lend bit-perfect and the volume
        // lock for that path only; the saved preferences never change.
        let (opted_in, display, ddplus) = status.receiver_gate(output.device.as_deref());
        let switch_on = spatial::receiver_switch_on(opted_in, display, ddplus);
        let unity = slider_unity(&status.volume.lock().unwrap());
        let shared_ref = shared.map(Arc::as_ref);
        let normalization_clear = super::user_norm_db(status, shared_ref).is_none()
            && super::user_norm_gain(status, shared_ref) == 1.0;
        let gain_unity = player.volume() == 1.0 && level() == 1.0
            && f32::from_bits(status.active_norm.load(Ordering::Relaxed)) == 1.0
            && f32::from_bits(status.faded.load(Ordering::Relaxed)) == 0.0;
        let receiver_candidate = source.as_ref().filter(|song| {
            !native_blocks
                && song.can_bitstream()
                && !song.active.load(Ordering::Acquire)
                && output.mixer_rate == 48_000 && output.mixer_channels == 2
                && output.device.is_some()
                && !settling
                && length.is_some_and(|d| at + Duration::from_millis(500) < d)
                && self.failed_ddplus != Some((song.id, output.generation))
                && self.passthrough_allowed(song.id, output.generation, output.encoded(), queued.is_some())
        });
        let receiver_conditions = spatial::ReceiverConditions {
            opted_in, display, ddplus,
            slider_unity: unity,
            effects_clear: status.windows_effects_clear(),
            speed_unity: status.speed_pref() == 1.0,
            normalization_clear,
            gain_unity,
            muted: status.master_muted.load(Ordering::Acquire),
            sleeping,
            fading: !fading.is_empty(),
            ramping: status.meter_ramping.load(Ordering::Relaxed),
            seeking: output.seeking,
            hushed: status.hushed.load(Ordering::Relaxed),
            queued: queued.is_some_and(|q| q.phase.load(Ordering::Acquire) == STARTED),
            settling,
            mixing: status.mixing(),
            encoded: output.encoded(),
            candidate: receiver_candidate.is_some(),
        };
        let receiver_want = spatial::receiver_override_wanted(&receiver_conditions)
            && !native_blocks
            && output.remote.is_none() && output.asio.is_none()
            && !output.lost.load(Ordering::Acquire)
            && matches!(output.mode, OutputMode::Shared | OutputMode::WasapiExclusive)
            && sleep_vol == 1.0
            && fade_out.load(Ordering::Relaxed) == 0
            && (output.sink.is_some() || output.exclusive.is_some());
        if receiver_want != status.receiver_override.load(Ordering::Acquire) {
            status.receiver_override.store(receiver_want, Ordering::Release);
            output.sync_mode_flags_live(status, !fading.is_empty(), sleep_vol, settling);
            sync_norm_gains(status, shared.map(Arc::as_ref), norm, queued, fading);
            if receiver_want {
                sync_players_volume(player, fading, status, output, sleep_vol);
            } else if output.encoded() {
                // Keep the mixer muted until the PCM reopen restores its own gain.
                status.master_muted.store(true, Ordering::Release);
            } else {
                sync_players_volume(player, fading, status, output, sleep_vol);
            }
            changed = true;
        }
        let direct = current != 0 && self.drained_output.take() == Some(output.generation);
        let route_gate = spatial::PassthroughConditions {
            switch_on,
            display_audio: output.exclusive.as_ref().is_some_and(|s| s.info.display_audio),
            receiver_want,
            direct,
            encoded: output.encoded(),
        };
        let pass = source.filter(|song| {
            !native_blocks && !self.native.has_worker()
                && song.can_bitstream() && output.mixer_rate == 48_000 && output.mixer_channels == 2
                && spatial::passthrough_route_allowed(&route_gate)
                && !status.master_muted.load(Ordering::Acquire) && !sleeping
                && self.passthrough_allowed(song.id, output.generation, output.encoded(), queued.is_some())
                && crate::native_atmos::can_pass(status.bit_perfect(), status.volume_locked(),
                    player.volume() * level(), status.mixing())
        });
        // A display endpoint that takes the bitstream gets it instead of a
        // decoder graph and mixer competing for the same track.
        if !output.encoded() && !output.lost.load(Ordering::Acquire)
            && let (Some(song), Some(track)) = (pass, shared)
            && output.device.is_some()
            && !song.active.load(Ordering::Acquire) && !settling
            && length.is_some_and(|d| at + Duration::from_millis(500) < d)
        {
            // Join the feeder before sampling its final clock. Neither
            // exclusive client may pull while the other owns the mixer.
            output.close();
            let opened = ddplus_transport(track, status, position(song_ms), self.pcm_from).and_then(|(transport, clock)| {
                let meter = Meter::new(transport, status.clone(), 0, fade_out.clone(), false, track.tempo.clone())
                    .with_stream(track).with_norm(norm.clone());
                *player = ddplus_player(&output.mixer, meter);
                *song_ms = clock;
                output.open_ddplus(tx.clone(), status, song, song_ms)
            });
            if let Err(e) = opened {
                log::info!("Dolby: DD+ passthrough unavailable ({e}), restoring PCM");
                status.receiver_override.store(false, Ordering::Release);
                reopen_pcm(output, tx.clone(), status, player, fading, sleep_vol, shared.map(Arc::as_ref), norm, queued);
                self.failed_on(song.id, output.generation);
            }
        } else if direct {
            status.receiver_override.store(false, Ordering::Release);
            reopen_pcm(output, tx.clone(), status, player, fading, sleep_vol, shared.map(Arc::as_ref), norm, queued);
        }
        let mut route = None;
        if let Some(stream) = &output.exclusive && let Some(encoded) = &stream.encoded
            && !output.lost.load(Ordering::Acquire)
        {
            let intended = pass.is_some_and(|s| Arc::ptr_eq(s, encoded));
            let end = stream.encoded_end();
            if end == Some(EncodedEnd::Aborted) || (end.is_none() && !intended) {
                let id = encoded.id;
                status.receiver_override.store(false, Ordering::Release);
                reopen_pcm(output, tx.clone(), status, player, fading, sleep_vol, shared.map(Arc::as_ref), norm, queued);
                if intended { self.failed_on(id, output.generation); }
            } else if intended && end.is_none() && stream.rendered_periods() > 0 {
                route = Some(Route::Passthrough);
            }
        }
        let at = position(song_ms).saturating_sub(status.latency());
        let native_route = self.native.update(source.filter(|_| output.sink.is_some() && queued.is_none()
                && status.native_effects_bypassed() && !receiver_want
                && !status.master_muted.load(Ordering::Acquire)
                && status.windows_native_route(output.device.as_deref())),
            output.device.as_deref(), output.generation, at.as_millis() as u64, player.volume(), level());
        #[cfg(test)]
        status.output_epoch.store(output.generation, Ordering::Release);
        let pending_now = self.native.pending();
        if pending_now != native_pending {
            status.set_windows_native_pending(pending_now);
            if pending_now {
                status.master_muted.store(true, Ordering::Release);
            } else {
                sync_players_volume(player, fading, status, output, sleep_vol);
            }
            changed = true;
        }
        let next = route.or(native_route).zip(source).map(|(route, song)| Playing {
            generation: current, source: song.id, route,
        });
        if pending_now {
            let retiring = self.retiring_playing(current, current_native.map(|song| song.id));
            changed |= status.publish_pending_route(retiring);
        } else {
            changed |= status.publish_route(next);
        }
        changed
    }
}

#[cfg(test)]
mod retirement_tests {
    use super::*;

    #[test]
    fn pending_native_blocks_passthrough_and_keeps_route_until_teardown() {
        let mut playback = Playback::default();
        let song = crate::native_atmos::Source::for_test();
        playback.native.force_retiring_for_test(&song, Some(Route::Objects));
        assert!(playback.native.pending());
        assert!(!playback.passthrough_allowed(7, 3, false, false));
        assert!(!playback.passthrough_allowed(7, 3, true, true),
            "an encoded stream must not start while the native graph is retiring");
        assert_eq!(playback.retiring_playing(7, Some(song.id)).map(|p| (p.generation, p.source, p.route)),
            Some((7, song.id, Route::Objects)));
        assert!(playback.retiring_playing(7, Some(song.id + 1000)).is_none(),
            "a retiring route must not label a replacement song");
        assert!(playback.retiring_playing(0, Some(song.id)).is_none());

        let status = AudioStatus::default();
        let playing = Playing { generation: 7, source: song.id, route: Route::Objects };
        assert!(status.publish_route(Some(playing)));
        // The current song's route stays visible while its graph retires.
        assert!(!status.publish_pending_route(Some(playing)));
        assert_eq!(status.windows_route(7, Some(song.id)), Some(Route::Objects));
        assert!(status.native_dolby.load(Ordering::Acquire));
        // A stale route for another song stays stored, but must not suppress
        // the new song's stereo visualizer.
        assert!(status.publish_pending_route(None));
        assert!(!status.native_dolby.load(Ordering::Acquire));
        assert_eq!(status.windows_route(7, Some(song.id)), Some(Route::Objects));
        // Only the owning worker's teardown confirmation clears it.
        assert!(status.publish_route(None));
        assert_eq!(status.windows_route(7, Some(song.id)), None);

        playback.native.clear_retiring_for_test();
        assert!(playback.passthrough_allowed(7, 3, false, false));
        assert!(playback.passthrough_allowed(7, 3, true, true));
    }
}
