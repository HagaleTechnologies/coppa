//! CPAL audio backend for real hardware I/O.

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, StreamConfig};
use std::str::FromStr;

use std::sync::Arc;
use std::time::Instant;

use crate::capability::{choose_format, FormatRange};
use crate::playout::{fill_output, CallbackState, PlaybackProgress, ProgressShared};
use crate::ringbuf::{audio_ring, AudioRingConsumer, AudioRingProducer};
use crate::{
    coppa_stream_support, AudioDevice, AudioSink, AudioSource, ConfigRange, DeviceProbe,
    DeviceSupport, Direction, Support,
};

/// A device's own name and cpal id as the host reports them, e.g.
/// `Default Audio Device (alsa:default)`; either part is `unknown` when the
/// host cannot say.
fn name_of(device: &cpal::Device) -> String {
    let name = device
        .description()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let id = device
        .id()
        .map(|id| id.to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    format!("{name} ({id})")
}

fn config_range(range: &cpal::SupportedStreamConfigRange) -> ConfigRange {
    ConfigRange {
        channels: range.channels(),
        min_sample_rate: range.min_sample_rate(),
        max_sample_rate: range.max_sample_rate(),
        sample_format: range.sample_format().to_string(),
        is_f32: range.sample_format() == SampleFormat::F32,
    }
}

fn direction_support(
    device: &cpal::Device,
    direction: Direction,
    sample_rate: u32,
) -> Option<Support> {
    let ranges: Vec<_> = match direction {
        Direction::Input => device
            .supported_input_configs()
            .ok()?
            .map(|r| config_range(&r))
            .collect(),
        Direction::Output => device
            .supported_output_configs()
            .ok()?
            .map(|r| config_range(&r))
            .collect(),
    };
    if ranges.is_empty() {
        None
    } else {
        Some(coppa_stream_support(&ranges, direction, sample_rate))
    }
}

pub fn list_cpal_device_support(sample_rate: u32) -> Result<Vec<DeviceSupport>> {
    let host = cpal::default_host();
    Ok(host
        .devices()
        .map_err(|e| anyhow!("Failed to list devices: {}", e))?
        .map(|device| DeviceSupport {
            name: device
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| "Unknown".into()),
            id: device
                .id()
                .map(|id| id.to_string())
                .unwrap_or_else(|_| "unknown".into()),
            input: direction_support(&device, Direction::Input, sample_rate),
            output: direction_support(&device, Direction::Output, sample_rate),
        })
        .collect::<Vec<_>>())
}

pub fn cpal_backend_name() -> &'static str {
    cpal::default_host().id().name()
}

/// Build and immediately release a stream without starting capture or playback.
pub fn probe_cpal_device(
    direction: Direction,
    name: Option<&str>,
    sample_rate: u32,
) -> DeviceProbe {
    let host = cpal::default_host();
    let requested = name.filter(|name| !name.is_empty());
    let audio_direction = match direction {
        Direction::Input => AudioDirection::Input,
        Direction::Output => AudioDirection::Output,
    };
    // COP-64's resolver, so doctor picks the device tx, rx and tune would:
    // a unique name match, never the first of several.
    let device = if let Some(name) = requested {
        let resolved = match direction {
            Direction::Input => resolve_input_device(Some(name), None),
            Direction::Output => resolve_output_device(Some(name), None),
        };
        match resolved {
            Ok(Some(device)) => device,
            Ok(None) => return DeviceProbe::NoDefault,
            Err(error) => match error.downcast_ref::<DeviceSelectionError>() {
                Some(DeviceSelectionError::AmbiguousName { .. }) => {
                    return DeviceProbe::Ambiguous {
                        error: error.to_string(),
                    }
                }
                _ => {
                    let available = match direction {
                        Direction::Input => host.input_devices(),
                        Direction::Output => host.output_devices(),
                    };
                    let available = available
                        .map(|devices| {
                            devices
                                .filter_map(|device| {
                                    device
                                        .description()
                                        .ok()
                                        .map(|info| info.name().to_string())
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    return DeviceProbe::NoMatch { available };
                }
            },
        }
    } else {
        let selected = match direction {
            Direction::Input => host.default_input_device(),
            Direction::Output => host.default_output_device(),
        };
        match selected {
            Some(device) => device,
            None => return DeviceProbe::NoDefault,
        }
    };
    let device_name = name_of(&device);
    let failed = |error: String| DeviceProbe::OpenFailed {
        device: device_name.clone(),
        error,
        advertised: direction_support(&device, direction, sample_rate),
    };
    // COP-64's format choice (lane 0), the same config CpalSource/CpalSink
    // and LiveSource/LiveSink open; there is no separate doctor format.
    let config = match choose_device_config(&device, audio_direction, sample_rate, sample_rate, 0) {
        Ok(config) => config,
        Err(error) => return failed(error.to_string()),
    };
    let format = crate::OpenedFormat {
        channels: config.channels,
        sample_rate: config.sample_rate,
    };
    let stream = match direction {
        Direction::Input => device.build_input_stream(
            config,
            |_: &[f32], _: &cpal::InputCallbackInfo| {},
            |error| tracing::debug!(error = %error, "doctor probe stream error"),
            None,
        ),
        Direction::Output => device.build_output_stream(
            config,
            |data: &mut [f32], _: &cpal::OutputCallbackInfo| data.fill(0.0),
            |error| tracing::debug!(error = %error, "doctor probe stream error"),
            None,
        ),
    };
    match stream {
        Ok(stream) => {
            drop(stream);
            DeviceProbe::Opened {
                device: device_name,
                format,
            }
        }
        Err(error) => failed(error.to_string()),
    }
}

/// The host's default input and output devices, named and identified the
/// way `list_cpal_devices` names and identifies every device.
pub fn default_cpal_devices() -> crate::DefaultDevices {
    let host = cpal::default_host();
    let describe = |device: cpal::Device| crate::DefaultDevice {
        name: device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "Unknown".to_string()),
        id: device.id().ok().map(|id| id.to_string()),
    };
    crate::DefaultDevices {
        input: host.default_input_device().map(describe),
        output: host.default_output_device().map(describe),
    }
}

/// List audio devices via CPAL.
pub fn list_cpal_devices() -> Result<Vec<AudioDevice>> {
    let host = cpal::default_host();
    let mut devices = Vec::new();

    for device in host
        .devices()
        .map_err(|e| anyhow!("Failed to list devices: {}", e))?
    {
        let name = device
            .description()
            .map(|d| d.name().to_string())
            .unwrap_or_else(|_| "Unknown".to_string());
        let mut max_sr = 0u32;
        let mut in_ch = 0u16;
        let mut out_ch = 0u16;

        if let Ok(configs) = device.supported_input_configs() {
            for config in configs {
                in_ch = in_ch.max(config.channels());
                max_sr = max_sr.max(config.max_sample_rate());
            }
        }
        if let Ok(configs) = device.supported_output_configs() {
            for config in configs {
                out_ch = out_ch.max(config.channels());
                max_sr = max_sr.max(config.max_sample_rate());
            }
        }

        devices.push(AudioDevice {
            name,
            id: device.id().ok().map(|id| id.to_string()),
            max_sample_rate: max_sr,
            input_channels: in_ch,
            output_channels: out_ch,
        });
    }

    Ok(devices)
}

/// Wrapper around `cpal::Stream` with a debug-mode assertion that the
/// stream is dropped on the same thread it was created on.
///
/// The compiler derives `Send` from the fields: `cpal::Stream`, which cpal
/// asserts is `Send` for each host it ships, and the debug-only `ThreadId`.
/// The `cpal_types_are_send` test names this type, so a cpal upgrade or
/// host feature that makes the stream non-`Send` fails the build here.
/// Creating and dropping a stream on one thread is Coppa's runtime
/// convention (the daemon builds each source and sink on the worker thread
/// that uses it). The debug drop check enforces that convention; it is not
/// what makes moving the wrapper sound.
struct SendStream {
    inner: cpal::Stream,
    #[cfg(debug_assertions)]
    created_on: std::thread::ThreadId,
}

impl SendStream {
    fn new(stream: cpal::Stream) -> Self {
        Self {
            inner: stream,
            #[cfg(debug_assertions)]
            created_on: std::thread::current().id(),
        }
    }
}

impl Drop for SendStream {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            std::thread::current().id(),
            self.created_on,
            "SendStream must be dropped on the same thread it was created on"
        );
    }
}

impl std::ops::Deref for SendStream {
    type Target = cpal::Stream;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

/// CPAL-based audio source for capturing audio from hardware.
pub struct CpalSource {
    consumer: AudioRingConsumer,
    stream: Option<SendStream>,
    /// COP-304: the first terminal error the current stream's error
    /// callback reported; replaced on every `start()`.
    failure: Arc<StreamFailure>,
    device: cpal::Device,
    config: StreamConfig,
    channel: u16,
}

/// CPAL-based audio sink for playing audio through hardware.
///
/// `write` is nonblocking and lossless from the caller's point of view: it
/// accepts at most the TX ring's free space and returns that count, so a
/// caller retains and retries the unwritten suffix. Use
/// [`CpalSink::playback_progress`] to learn when accepted samples have been
/// consumed by the device callback and are predicted to have finished playing.
pub struct CpalSink {
    producer: AudioRingProducer,
    stream: Option<SendStream>,
    /// Progress published by the current stream's output callback; replaced
    /// on every `start()` so counts never carry across streams.
    progress: Option<Arc<ProgressShared>>,
    /// Outstanding `discard_buffered` request on the current stream.
    flush_request: Option<u64>,
    /// Cumulative flushed count already reported on the current stream.
    flushed_reported: u64,
    device: cpal::Device,
    config: StreamConfig,
    channel: u16,
}

impl CpalSource {
    /// The opened device's name and cpal id (see `name_of`), also for the
    /// default device, e.g. `Default Audio Device (alsa:default)`.
    pub fn device_name(&self) -> String {
        name_of(&self.device)
    }

    /// Create a new CPAL source using the default input device.
    ///
    /// You must call `start()` before `read()` will return any data. On a
    /// running stream, `read()` fails once the stream reported a terminal
    /// error (anything but an xrun or a refused real-time promotion, see
    /// `is_terminal_stream_error`) or its capture callback is gone, so a lost
    /// device is an error rather than endless silence (COP-304).
    ///
    /// The stream runs at the rate the device offers closest to
    /// `sample_rate` (`sample_rate` itself when the device offers it), and
    /// `sample_rate()` reports that rate.
    pub fn new(sample_rate: u32, buffer_size: usize) -> Result<Self> {
        Self::with_options(None, sample_rate, sample_rate, buffer_size, 0)
    }

    /// Create a CPAL source from a specific device.
    ///
    /// The stream runs at the rate the device offers closest to
    /// `sample_rate` (`sample_rate` itself when the device offers it), and
    /// `sample_rate()` reports that rate.
    pub fn from_device(device: cpal::Device, sample_rate: u32, buffer_size: usize) -> Result<Self> {
        Self::with_options(Some(device), sample_rate, sample_rate, buffer_size, 0)
    }

    pub fn with_options(
        device: Option<cpal::Device>,
        engine_rate: u32,
        preferred_rate: u32,
        buffer_size: usize,
        channel: u16,
    ) -> Result<Self> {
        let _ = buffer_size;
        let device = match device {
            Some(d) => d,
            None => cpal::default_host()
                .default_input_device()
                .ok_or_else(|| anyhow!("No input device available"))?,
        };
        let config = choose_device_config(
            &device,
            AudioDirection::Input,
            engine_rate,
            preferred_rate,
            channel,
        )?;
        let (_producer, consumer) = audio_ring(64);
        Ok(Self {
            consumer,
            stream: None,
            failure: Arc::default(),
            device,
            config,
            channel,
        })
    }
}

impl AudioSource for CpalSource {
    fn read(&mut self, buf: &mut [f32]) -> Result<usize> {
        // COP-292: wait for 20 ms of audio at the device rate (or a full
        // `buf`), not the first write, so a callback that delivers one
        // period in several pieces wakes the input pump once per chunk.
        if self.stream.is_some() && self.failure.reason().is_none() {
            let wanted = capture_wait_samples(self.config.sample_rate, buf.len());
            self.consumer
                .wait_for_samples(wanted, std::time::Duration::from_millis(100));
        }
        read_capture(
            &mut self.consumer,
            self.stream.is_some(),
            &self.failure,
            buf,
        )
    }

    fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    fn start(&mut self) -> Result<()> {
        let (mut producer, consumer) = audio_ring(8192);
        self.consumer = consumer;
        let failure = Arc::new(StreamFailure::default());
        self.failure = failure.clone();

        let channels = self.config.channels as usize;
        let channel = self.channel as usize;
        let stream = self
            .device
            .build_input_stream(
                self.config,
                move |data: &[f32], _: &cpal::InputCallbackInfo| {
                    for frames in data.chunks(1024 * channels) {
                        let mut mono = [0.0f32; 1024];
                        let n = extract_lane(frames, channels, channel, &mut mono);
                        producer.write(&mono[..n]);
                    }
                },
                input_error_callback(failure),
                None,
            )
            .map_err(|e| anyhow!("Failed to build input stream: {}", e))?;

        stream
            .play()
            .map_err(|e| anyhow!("Failed to start input stream: {}", e))?;
        self.stream = Some(SendStream::new(stream));
        Ok(())
    }

    fn stop(&mut self) -> Result<()> {
        if let Some(stream) = self.stream.take() {
            stream
                .pause()
                .map_err(|e| anyhow!("Failed to pause input stream: {}", e))?;
        }
        Ok(())
    }
}

impl CpalSink {
    /// The opened device's name and cpal id (see `name_of`), also for the
    /// default device, e.g. `Default Audio Device (alsa:default)`.
    pub fn device_name(&self) -> String {
        name_of(&self.device)
    }

    /// Create a new CPAL sink using the default output device.
    ///
    /// You must call `start()` before `write()` will output audio.
    ///
    /// The stream runs at the rate the device offers closest to
    /// `sample_rate` (`sample_rate` itself when the device offers it), and
    /// `sample_rate()` reports that rate.
    pub fn new(sample_rate: u32, buffer_size: usize) -> Result<Self> {
        Self::with_options(None, sample_rate, sample_rate, buffer_size, 0)
    }

    /// Create a CPAL sink from a specific device.
    ///
    /// The stream runs at the rate the device offers closest to
    /// `sample_rate` (`sample_rate` itself when the device offers it), and
    /// `sample_rate()` reports that rate.
    pub fn from_device(device: cpal::Device, sample_rate: u32, buffer_size: usize) -> Result<Self> {
        Self::with_options(Some(device), sample_rate, sample_rate, buffer_size, 0)
    }

    pub fn with_options(
        device: Option<cpal::Device>,
        engine_rate: u32,
        preferred_rate: u32,
        buffer_size: usize,
        channel: u16,
    ) -> Result<Self> {
        let _ = buffer_size;
        let device = match device {
            Some(d) => d,
            None => cpal::default_host()
                .default_output_device()
                .ok_or_else(|| anyhow!("No output device available"))?,
        };
        let config = choose_device_config(
            &device,
            AudioDirection::Output,
            engine_rate,
            preferred_rate,
            channel,
        )?;
        let (producer, _consumer) = audio_ring(64);
        Ok(Self {
            producer,
            stream: None,
            progress: None,
            flush_request: None,
            flushed_reported: 0,
            device,
            config,
            channel,
        })
    }

    /// Return a coherent progress snapshot without blocking for playback.
    /// Fails when the stream is not running, has failed, or its playback
    /// timing cannot be established. start() begins a new count at zero.
    ///
    /// A caller that has had `target` samples accepted by `write` on this
    /// started stream knows they have played once
    /// `consumed_samples >= target && remaining.is_zero()`
    /// ([`PlaybackProgress::has_played`]).
    pub fn playback_progress(&self) -> Result<PlaybackProgress> {
        running_progress(self.stream.is_some(), self.progress.as_deref())?
            .progress_at(Instant::now())
    }
}

/// Whether a stream error callback, input or output, ends the stream.
/// CPAL reports an xrun through the error callback and then recovers the
/// stream itself, so an underrun or overrun is not terminal; nor is a
/// refused real-time promotion, of which cpal says "Audio will still play".
/// Every other kind fails the stream, including `DeviceChanged` (a stream
/// rerouted away from the radio interface is lost audio for a modem) and
/// any kind a later cpal adds (`ErrorKind` is `#[non_exhaustive]`).
fn is_terminal_stream_error(kind: cpal::ErrorKind) -> bool {
    !matches!(
        kind,
        cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied
    )
}

/// COP-304: the first terminal error a capture stream's error callback
/// reported, as its display text. Set once; later errors keep the first.
#[derive(Debug, Default)]
struct StreamFailure(std::sync::OnceLock<String>);

impl StreamFailure {
    fn fail(&self, err: &cpal::Error) {
        let _ = self.0.set(err.to_string());
    }

    fn reason(&self) -> Option<&str> {
        self.0.get().map(String::as_str)
    }
}

/// The capture stream's error callback: a terminal error is recorded in
/// `failure` (so the next `read` fails) and logged at ERROR; an xrun or a
/// refused real-time promotion is logged at WARN and changes nothing.
fn input_error_callback(failure: Arc<StreamFailure>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |err: cpal::Error| {
        if is_terminal_stream_error(err.kind()) {
            failure.fail(&err);
            tracing::error!(error = %err, "CPAL input error");
        } else {
            tracing::warn!(error = %err, "CPAL input overrun (stream recovered)");
        }
    }
}

/// The playback stream's error callback: a terminal error fails the
/// stream's progress state (so writes and progress reads fail) and is
/// logged at ERROR; an xrun is logged at WARN and changes nothing.
fn output_error_callback(
    progress: Arc<ProgressShared>,
) -> impl FnMut(cpal::Error) + Send + 'static {
    move |err: cpal::Error| {
        if is_terminal_stream_error(err.kind()) {
            progress.fail();
            tracing::error!(error = %err, "CPAL output error");
        } else {
            tracing::warn!(error = %err, "CPAL output underrun (stream recovered)");
        }
    }
}

/// One capture read. On a running stream it fails once the error callback
/// recorded a terminal error (the device is gone, buffered samples are
/// moot), and once the capture callback is gone (the ring's producer was
/// dropped) after returning what the ring still holds. Before `start` and
/// after `stop` (`stream_running` false) it only reads the ring, so the
/// placeholder ring's dropped producer never reads as a failure.
///
/// COP-292 rule: a read that blocks until audio arrives must also wake on
/// the failure flag and on the producer's abandonment, or a lost device
/// leaves the reader blocked forever.
/// Samples a capture read waits for: 20 ms at the device's rate, capped at
/// the caller's buffer (COP-292).
fn capture_wait_samples(device_rate: u32, buf_len: usize) -> usize {
    buf_len.min((device_rate / 50).max(1) as usize)
}

fn read_capture(
    consumer: &mut AudioRingConsumer,
    stream_running: bool,
    failure: &StreamFailure,
    buf: &mut [f32],
) -> Result<usize> {
    if stream_running {
        if let Some(reason) = failure.reason() {
            return Err(anyhow!("input stream failed: {reason}"));
        }
    }
    let n = consumer.read(buf);
    if stream_running && n == 0 && consumer.is_abandoned() {
        return Err(anyhow!("input stream callback is gone"));
    }
    Ok(n)
}

/// The current stream's progress state, or an error when no stream is
/// running (before `start`, after `stop`).
fn running_progress(
    stream_running: bool,
    progress: Option<&ProgressShared>,
) -> Result<&ProgressShared> {
    match progress {
        Some(progress) if stream_running => Ok(progress),
        _ => Err(anyhow!("output stream is not running")),
    }
}

/// Nonblocking, capped write into a running stream's TX ring: fails for a
/// stopped, failed, or callback-less stream, and otherwise accepts at most
/// the ring's free space so the caller retains the rest.
fn write_capped(
    producer: &mut AudioRingProducer,
    stream_running: bool,
    progress: Option<&ProgressShared>,
    samples: &[f32],
) -> Result<usize> {
    let progress = running_progress(stream_running, progress)?;
    if progress.is_failed() {
        return Err(anyhow!("output stream failed"));
    }
    if producer.is_abandoned() {
        return Err(anyhow!("output stream callback is gone"));
    }
    // Offer only what fits, so retained backpressure is a short count for
    // the caller to retry, not a drop counted as overflow.
    let take = samples.len().min(producer.available());
    Ok(producer.write(&samples[..take]))
}

impl AudioSink for CpalSink {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        write_capped(
            &mut self.producer,
            self.stream.is_some(),
            self.progress.as_deref(),
            samples,
        )
    }

    fn sample_rate(&self) -> u32 {
        self.config.sample_rate
    }

    fn start(&mut self) -> Result<()> {
        // Drop any previous stream first so its callback can no longer
        // publish into a progress state a caller might still read.
        self.stop()?;
        let (producer, mut consumer) = audio_ring(8192);
        let progress = Arc::new(ProgressShared::new(Instant::now()));
        let callback_progress = progress.clone();
        let error_progress = progress.clone();
        let mut callback_state = CallbackState::new(self.config.sample_rate);
        let callback_rate = self.config.sample_rate;
        let channels = self.config.channels as usize;
        let channel = self.channel as usize;

        let stream = self
            .device
            .build_output_stream(
                self.config,
                move |data: &mut [f32], info: &cpal::OutputCallbackInfo| {
                    let entry = Instant::now();
                    let ts = info.timestamp();
                    let delay = ts.playback.checked_duration_since(ts.callback);
                    for (chunk_index, frames) in data.chunks_mut(1024 * channels).enumerate() {
                        let mut mono = [0.0f32; 1024];
                        let count = frames.len() / channels;
                        let offset = std::time::Duration::from_secs_f64(
                            (chunk_index * 1024) as f64 / callback_rate as f64,
                        );
                        fill_output(
                            &mut consumer,
                            &mut mono[..count],
                            &callback_progress,
                            &mut callback_state,
                            entry + offset,
                            delay,
                        );
                        route_lane(&mono[..count], frames, channels, channel);
                    }
                },
                output_error_callback(error_progress),
                None,
            )
            .map_err(|e| anyhow!("Failed to build output stream: {}", e))?;

        stream
            .play()
            .map_err(|e| anyhow!("Failed to start output stream: {}", e))?;
        self.producer = producer;
        self.progress = Some(progress);
        self.flush_request = None;
        self.flushed_reported = 0;
        self.stream = Some(SendStream::new(stream));
        Ok(())
    }

    /// The TX ring's consumer lives in the output callback, so the drop is
    /// served there on its next run (see `fill_output`). A stopped or failed
    /// stream will never play what its ring holds: nothing to wait for.
    fn discard_buffered(&mut self) -> Result<Option<u64>> {
        let progress = match self.progress.as_deref() {
            Some(progress) if self.stream.is_some() && !progress.is_failed() => progress,
            _ => {
                self.flush_request = None;
                return Ok(Some(0));
            }
        };
        let request = *self
            .flush_request
            .get_or_insert_with(|| progress.request_flush());
        Ok(progress.flush_result(request).map(|total| {
            self.flush_request = None;
            let dropped = total - self.flushed_reported;
            self.flushed_reported = total;
            dropped
        }))
    }

    fn stop(&mut self) -> Result<()> {
        self.progress = None;
        self.flush_request = None;
        if let Some(stream) = self.stream.take() {
            stream
                .pause()
                .map_err(|e| anyhow!("Failed to pause output stream: {}", e))?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AudioDirection {
    Input,
    Output,
}

impl AudioDirection {
    fn label(self) -> &'static str {
        match self {
            Self::Input => "input",
            Self::Output => "output",
        }
    }
    fn available(self, d: &AudioDevice) -> bool {
        match self {
            Self::Input => d.input_channels > 0,
            Self::Output => d.output_channels > 0,
        }
    }
}

/// Why a named audio device could not be selected.
///
/// Marked `#[non_exhaustive]`: a match outside this crate needs a wildcard arm.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum DeviceSelectionError {
    MissingName {
        direction: &'static str,
        name: String,
    },
    AmbiguousName {
        direction: &'static str,
        name: String,
        candidates: Vec<String>,
    },
    MissingId {
        direction: &'static str,
        id: String,
    },
    WrongDirection {
        direction: &'static str,
        id: String,
    },
}

impl std::fmt::Display for DeviceSelectionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::MissingName { direction, name } => write!(f, "{direction} audio device name {name:?} not found; run `coppa devices` to list available devices"),
            Self::AmbiguousName { direction, name, candidates } => write!(f, "{direction} device name {name:?} matches {} devices: {}. Select one by its ID from `coppa devices`: --device-id for coppa rx/tx/tune, --{direction}-device-id for coppa tnc, or [audio] {direction}_device_id in coppad.toml.", candidates.len(), candidates.join("; ")),
            Self::MissingId { direction, id } => write!(f, "{direction} audio device ID {id:?} not found; run `coppa devices` to list available IDs"),
            Self::WrongDirection { direction, id } => write!(f, "{direction} audio device ID {id:?} has no {direction} channels; run `coppa devices` to check directions"),
        }
    }
}
impl std::error::Error for DeviceSelectionError {}

fn candidate_label(d: &AudioDevice) -> String {
    format!(
        "{} [id: {}]",
        d.name,
        d.id.as_deref().unwrap_or("unavailable")
    )
}

fn resolve_candidate(
    inventory: &[AudioDevice],
    direction: AudioDirection,
    name: &str,
) -> std::result::Result<usize, DeviceSelectionError> {
    let needle = name.to_lowercase();
    let matches: Vec<usize> = inventory
        .iter()
        .enumerate()
        .filter(|(_, d)| direction.available(d) && d.name.to_lowercase().contains(&needle))
        .map(|(i, _)| i)
        .collect();
    match matches.as_slice() {
        [i] => Ok(*i),
        [] => Err(DeviceSelectionError::MissingName {
            direction: direction.label(),
            name: name.to_string(),
        }),
        _ => Err(DeviceSelectionError::AmbiguousName {
            direction: direction.label(),
            name: name.to_string(),
            candidates: matches
                .iter()
                .map(|i| candidate_label(&inventory[*i]))
                .collect(),
        }),
    }
}

fn resolve_id_candidate(
    inventory: &[AudioDevice],
    direction: AudioDirection,
    id: &str,
) -> std::result::Result<usize, DeviceSelectionError> {
    let Some(index) = inventory.iter().position(|d| d.id.as_deref() == Some(id)) else {
        return Err(DeviceSelectionError::MissingId {
            direction: direction.label(),
            id: id.to_string(),
        });
    };
    if !direction.available(&inventory[index]) {
        return Err(DeviceSelectionError::WrongDirection {
            direction: direction.label(),
            id: id.to_string(),
        });
    }
    Ok(index)
}

fn device_capable(device: &cpal::Device, direction: AudioDirection) -> bool {
    match direction {
        AudioDirection::Input => device
            .supported_input_configs()
            .map(|mut c| c.any(|r| r.channels() > 0))
            .unwrap_or(false),
        AudioDirection::Output => device
            .supported_output_configs()
            .map(|mut c| c.any(|r| r.channels() > 0))
            .unwrap_or(false),
    }
}

fn resolve_device(
    name: Option<&str>,
    id: Option<&str>,
    direction: AudioDirection,
) -> Result<Option<cpal::Device>> {
    let host = cpal::default_host();
    if let Some(id) = id {
        let parsed = cpal::DeviceId::from_str(id).map_err(|_| DeviceSelectionError::MissingId {
            direction: direction.label(),
            id: id.to_string(),
        })?;
        let device = host
            .device_by_id(&parsed)
            .ok_or_else(|| DeviceSelectionError::MissingId {
                direction: direction.label(),
                id: id.to_string(),
            })?;
        let candidate = AudioDevice {
            name: device
                .description()
                .map(|d| d.name().to_string())
                .unwrap_or_else(|_| "Unknown".into()),
            id: Some(parsed.to_string()),
            max_sample_rate: 0,
            input_channels: if device_capable(&device, AudioDirection::Input) {
                1
            } else {
                0
            },
            output_channels: if device_capable(&device, AudioDirection::Output) {
                1
            } else {
                0
            },
        };
        resolve_id_candidate(&[candidate], direction, &parsed.to_string())?;
        return Ok(Some(device));
    }
    let Some(name) = name.filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let devices: Vec<_> = host.devices()?.collect();
    let inventory: Vec<_> = devices
        .iter()
        .map(|d| AudioDevice {
            name: d
                .description()
                .map(|x| x.name().to_string())
                .unwrap_or_else(|_| "Unknown".into()),
            id: d.id().ok().map(|x| x.to_string()),
            max_sample_rate: 0,
            input_channels: if device_capable(d, AudioDirection::Input) {
                1
            } else {
                0
            },
            output_channels: if device_capable(d, AudioDirection::Output) {
                1
            } else {
                0
            },
        })
        .collect();
    let index = resolve_candidate(&inventory, direction, name)?;
    Ok(Some(devices[index].clone()))
}

pub fn resolve_input_device(name: Option<&str>, id: Option<&str>) -> Result<Option<cpal::Device>> {
    resolve_device(name, id, AudioDirection::Input)
}
pub fn resolve_output_device(name: Option<&str>, id: Option<&str>) -> Result<Option<cpal::Device>> {
    resolve_device(name, id, AudioDirection::Output)
}

/// Legacy lookup. Ambiguity and errors now produce no device.
pub fn find_input_device_by_name(name: &str) -> Option<cpal::Device> {
    resolve_input_device(Some(name), None).ok().flatten()
}
/// Legacy lookup. Ambiguity and errors now produce no device.
pub fn find_output_device_by_name(name: &str) -> Option<cpal::Device> {
    resolve_output_device(Some(name), None).ok().flatten()
}

fn choose_device_config(
    device: &cpal::Device,
    direction: AudioDirection,
    engine_rate: u32,
    preferred_rate: u32,
    channel: u16,
) -> Result<StreamConfig> {
    let map_range = |c: cpal::SupportedStreamConfigRange| FormatRange {
        channels: c.channels(),
        min_rate: c.min_sample_rate(),
        max_rate: c.max_sample_rate(),
        f32_format: c.sample_format() == cpal::SampleFormat::F32,
    };
    let ranges: Vec<_> = match direction {
        AudioDirection::Input => device.supported_input_configs()?.map(map_range).collect(),
        AudioDirection::Output => device.supported_output_configs()?.map(map_range).collect(),
    };
    let max_channels = ranges
        .iter()
        .filter(|r| r.f32_format)
        .map(|r| r.channels)
        .max()
        .unwrap_or(0);
    if max_channels > 0 && channel >= max_channels {
        let id = device
            .id()
            .map(|id| id.to_string())
            .unwrap_or_else(|_| "unavailable".into());
        let available = (0..max_channels)
            .map(|n| n.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(anyhow!(
            "{} channel {} is unavailable on device {:?}; available channels: {}",
            direction.label(),
            channel,
            id,
            available
        ));
    }
    let (channels, sample_rate) = choose_format(
        &ranges,
        direction.label(),
        engine_rate,
        preferred_rate,
        channel,
    )?;
    Ok(StreamConfig {
        channels,
        sample_rate,
        buffer_size: cpal::BufferSize::Default,
    })
}

fn extract_lane(interleaved: &[f32], channels: usize, channel: usize, mono: &mut [f32]) -> usize {
    let n = (interleaved.len() / channels).min(mono.len());
    for (dst, frame) in mono[..n].iter_mut().zip(interleaved.chunks_exact(channels)) {
        *dst = frame[channel];
    }
    n
}

fn route_lane(mono: &[f32], interleaved: &mut [f32], channels: usize, channel: usize) {
    interleaved.fill(0.0);
    for (sample, frame) in mono.iter().zip(interleaved.chunks_exact_mut(channels)) {
        frame[channel] = *sample;
    }
}

/// A live input stream with automatic hardware-to-engine rate conversion.
pub struct LiveSource {
    inner: LiveSourceInner,
    device_name: String,
    hardware_rate: u32,
}
enum LiveSourceInner {
    // Boxed like `LiveSinkInner::Direct`: COP-304's failure flag took
    // `CpalSource` past clippy's `large_enum_variant` limit.
    Direct(Box<CpalSource>),
    Resampled(Box<crate::resampler::ResamplingSource<CpalSource>>),
}
impl LiveSource {
    pub fn new(
        device: Option<cpal::Device>,
        engine_rate: u32,
        preferred_hw_rate: u32,
        buffer_size: usize,
        channel: u16,
    ) -> Result<Self> {
        let source =
            CpalSource::with_options(device, engine_rate, preferred_hw_rate, buffer_size, channel)?;
        let device_name = source.device_name();
        let hardware_rate = source.sample_rate();
        let inner = if hardware_rate == engine_rate {
            LiveSourceInner::Direct(Box::new(source))
        } else {
            LiveSourceInner::Resampled(Box::new(crate::resampler::ResamplingSource::new(
                source,
                engine_rate,
            )?))
        };
        Ok(Self {
            inner,
            device_name,
            hardware_rate,
        })
    }
    pub fn device_name(&self) -> &str {
        &self.device_name
    }
    pub fn hardware_rate(&self) -> u32 {
        self.hardware_rate
    }
}
impl AudioSource for LiveSource {
    fn read(&mut self, buf: &mut [f32]) -> Result<usize> {
        match &mut self.inner {
            LiveSourceInner::Direct(s) => s.read(buf),
            LiveSourceInner::Resampled(s) => s.read(buf),
        }
    }
    fn sample_rate(&self) -> u32 {
        match &self.inner {
            LiveSourceInner::Direct(s) => s.sample_rate(),
            LiveSourceInner::Resampled(s) => s.sample_rate(),
        }
    }
    fn start(&mut self) -> Result<()> {
        match &mut self.inner {
            LiveSourceInner::Direct(s) => s.start(),
            LiveSourceInner::Resampled(s) => s.start(),
        }
    }
    fn stop(&mut self) -> Result<()> {
        match &mut self.inner {
            LiveSourceInner::Direct(s) => s.stop(),
            LiveSourceInner::Resampled(s) => s.stop(),
        }
    }
}

/// A live output stream with bounded conversion and engine-unit progress.
pub struct LiveSink {
    inner: LiveSinkInner,
    device_name: String,
    hardware_rate: u32,
}
enum LiveSinkInner {
    Direct(Box<CpalSink>),
    Resampled(Box<crate::resampler::ResamplingSink<CpalSink>>),
}
impl LiveSink {
    pub fn new(
        device: Option<cpal::Device>,
        engine_rate: u32,
        preferred_hw_rate: u32,
        buffer_size: usize,
        channel: u16,
    ) -> Result<Self> {
        let sink =
            CpalSink::with_options(device, engine_rate, preferred_hw_rate, buffer_size, channel)?;
        let device_name = sink.device_name();
        let hardware_rate = sink.sample_rate();
        let inner = if hardware_rate == engine_rate {
            LiveSinkInner::Direct(Box::new(sink))
        } else {
            LiveSinkInner::Resampled(Box::new(crate::resampler::ResamplingSink::new(
                sink,
                engine_rate,
            )?))
        };
        Ok(Self {
            inner,
            device_name,
            hardware_rate,
        })
    }
    pub fn device_name(&self) -> &str {
        &self.device_name
    }
    pub fn hardware_rate(&self) -> u32 {
        self.hardware_rate
    }
    pub fn playback_progress(&self) -> Result<PlaybackProgress> {
        match &self.inner {
            LiveSinkInner::Direct(s) => s.playback_progress(),
            LiveSinkInner::Resampled(s) => {
                Ok(s.progress_from_hardware(s.inner().playback_progress()?))
            }
        }
    }
    pub fn finish_input(&mut self) -> Result<()> {
        AudioSink::finish_input(self)
    }
}
impl AudioSink for LiveSink {
    fn write(&mut self, samples: &[f32]) -> Result<usize> {
        match &mut self.inner {
            LiveSinkInner::Direct(s) => s.write(samples),
            LiveSinkInner::Resampled(s) => s.write(samples),
        }
    }
    fn sample_rate(&self) -> u32 {
        match &self.inner {
            LiveSinkInner::Direct(s) => s.sample_rate(),
            LiveSinkInner::Resampled(s) => s.sample_rate(),
        }
    }
    fn start(&mut self) -> Result<()> {
        match &mut self.inner {
            LiveSinkInner::Direct(s) => s.start(),
            LiveSinkInner::Resampled(s) => s.start(),
        }
    }
    fn stop(&mut self) -> Result<()> {
        match &mut self.inner {
            LiveSinkInner::Direct(s) => s.stop(),
            LiveSinkInner::Resampled(s) => s.stop(),
        }
    }
    fn finish_input(&mut self) -> Result<()> {
        match &mut self.inner {
            LiveSinkInner::Direct(s) => s.finish_input(),
            LiveSinkInner::Resampled(s) => s.finish_input(),
        }
    }
    fn discard_buffered(&mut self) -> Result<Option<u64>> {
        match &mut self.inner {
            LiveSinkInner::Direct(s) => s.discard_buffered(),
            LiveSinkInner::Resampled(s) => s.discard_buffered(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_wait_is_20_ms_at_the_device_rate() {
        assert_eq!(capture_wait_samples(48_000, 1024), 960);
        assert_eq!(capture_wait_samples(8_000, 1024), 160);
        assert_eq!(capture_wait_samples(48_000, 256), 256);
        assert_eq!(capture_wait_samples(0, 1024), 1);
    }

    #[test]
    fn cpal_types_are_send() {
        fn assert_send<T: Send>() {}
        assert_send::<CpalSource>();
        assert_send::<CpalSink>();
        assert_send::<SendStream>();
        assert_send::<cpal::Stream>();
        assert_send::<cpal::Device>();
    }

    #[test]
    fn cpal_ranges_convert_with_channels_rates_and_f32_flag() {
        use cpal::{SampleFormat, SupportedBufferSize, SupportedStreamConfigRange};
        for (format, label, is_f32) in [
            (SampleFormat::F32, "f32", true),
            (SampleFormat::I16, "i16", false),
        ] {
            let range = SupportedStreamConfigRange::new(
                1,
                8_000,
                96_000,
                SupportedBufferSize::Unknown,
                format,
            );
            assert_eq!(
                config_range(&range),
                crate::ConfigRange {
                    channels: 1,
                    min_sample_rate: 8_000,
                    max_sample_rate: 96_000,
                    sample_format: label.into(),
                    is_f32,
                }
            );
        }
    }

    #[test]
    fn probing_a_nonexistent_name_reports_no_match_in_both_directions() {
        for direction in [crate::Direction::Input, crate::Direction::Output] {
            assert!(matches!(
                crate::probe_device(direction, Some("NONEXISTENT_DEVICE_XYZ_12345"), 48_000),
                crate::DeviceProbe::NoMatch { .. }
            ));
        }
    }

    #[test]
    fn device_support_names_match_list_devices() {
        let support = crate::list_device_support(48_000).unwrap();
        let devices = crate::list_devices().unwrap();
        assert_eq!(
            support.iter().map(|d| &d.name).collect::<Vec<_>>(),
            devices.iter().map(|d| &d.name).collect::<Vec<_>>()
        );
    }

    #[test]
    fn the_backend_is_named() {
        assert!(crate::audio_backend_name().is_some());
    }

    fn fixture(name: &str, id: Option<&str>, input: u16, output: u16) -> AudioDevice {
        AudioDevice {
            name: name.into(),
            id: id.map(str::to_string),
            max_sample_rate: 48000,
            input_channels: input,
            output_channels: output,
        }
    }

    #[test]
    fn same_name_devices_are_ambiguous_in_stable_inventory_order() {
        let devices = vec![
            fixture("USB Audio", Some("alsa:radio-a"), 2, 2),
            fixture("USB Audio", Some("alsa:radio-b"), 2, 2),
        ];
        let err = resolve_candidate(&devices, AudioDirection::Input, "USB").unwrap_err();
        assert_eq!(
            err,
            DeviceSelectionError::AmbiguousName {
                direction: "input",
                name: "USB".into(),
                candidates: vec![
                    "USB Audio [id: alsa:radio-a]".into(),
                    "USB Audio [id: alsa:radio-b]".into()
                ]
            }
        );
        // COP-64 validate finding: the hint must name a selector that every
        // caller of this error accepts, not only the CLI's --device-id.
        let message = err.to_string();
        for selector in [
            "--device-id for coppa rx/tx/tune",
            "--input-device-id for coppa tnc",
            "[audio] input_device_id in coppad.toml",
        ] {
            assert!(message.contains(selector), "{message}");
        }
    }

    #[test]
    fn resolver_filters_direction_and_handles_unavailable_ids() {
        let devices = vec![
            fixture("USB input", None, 2, 0),
            fixture("USB output", Some("alsa:out"), 0, 2),
        ];
        assert_eq!(
            resolve_candidate(&devices, AudioDirection::Input, "USB").unwrap(),
            0
        );
        assert_eq!(
            resolve_candidate(&devices, AudioDirection::Output, "USB").unwrap(),
            1
        );
        assert_eq!(candidate_label(&devices[0]), "USB input [id: unavailable]");
        assert!(matches!(
            resolve_candidate(&devices, AudioDirection::Input, "missing"),
            Err(DeviceSelectionError::MissingName { .. })
        ));
        assert_eq!(
            resolve_id_candidate(&devices, AudioDirection::Output, "alsa:out").unwrap(),
            1
        );
        assert!(matches!(
            resolve_id_candidate(&devices, AudioDirection::Input, "alsa:out"),
            Err(DeviceSelectionError::WrongDirection { .. })
        ));
        assert!(matches!(
            resolve_id_candidate(&devices, AudioDirection::Output, "alsa:stale"),
            Err(DeviceSelectionError::MissingId { .. })
        ));
        assert!(matches!(
            resolve_id_candidate(&devices, AudioDirection::Input, "unavailable"),
            Err(DeviceSelectionError::MissingId { .. })
        ));
        assert!(resolve_input_device(None, None).unwrap().is_none());
        assert!(resolve_output_device(None, None).unwrap().is_none());
        assert!(resolve_input_device(None, Some("")).is_err());
    }

    #[test]
    fn chooses_stereo_when_mono_is_unavailable_and_rejects_bad_lane() {
        let stereo = [FormatRange {
            channels: 2,
            min_rate: 44100,
            max_rate: 44100,
            f32_format: true,
        }];
        assert_eq!(
            choose_format(&stereo, AudioDirection::Input.label(), 48000, 48000, 1).unwrap(),
            (2, 44100)
        );
        assert!(
            choose_format(&stereo, AudioDirection::Input.label(), 48000, 48000, 2)
                .unwrap_err()
                .to_string()
                .contains("input channel 2")
        );
        let both = [
            FormatRange {
                channels: 2,
                min_rate: 48000,
                max_rate: 48000,
                f32_format: true,
            },
            FormatRange {
                channels: 1,
                min_rate: 48000,
                max_rate: 48000,
                f32_format: true,
            },
        ];
        assert_eq!(
            choose_format(&both, AudioDirection::Output.label(), 48000, 48000, 0).unwrap(),
            (1, 48000)
        );
        assert!(
            choose_format(&both[1..], AudioDirection::Output.label(), 48000, 48000, 1).is_err()
        );
        assert!(choose_format(
            &[FormatRange {
                f32_format: false,
                ..both[0]
            }],
            AudioDirection::Output.label(),
            48000,
            48000,
            0
        )
        .is_err());
    }

    #[test]
    fn capture_and_playback_route_only_the_selected_mono_lane() {
        let mut mono = [0.0; 2];
        assert_eq!(extract_lane(&[1.0, 2.0, 3.0, 4.0], 2, 0, &mut mono), 2);
        assert_eq!(mono, [1.0, 3.0]);
        assert_eq!(extract_lane(&[1.0, 2.0, 3.0, 4.0], 2, 1, &mut mono), 2);
        assert_eq!(mono, [2.0, 4.0]);
        let mut stereo = [9.0; 4];
        route_lane(&[0.25, 0.75], &mut stereo, 2, 0);
        assert_eq!(stereo, [0.25, 0.0, 0.75, 0.0]);
        route_lane(&[0.25, 0.75], &mut stereo, 2, 1);
        assert_eq!(stereo, [0.0, 0.25, 0.0, 0.75]);
        let (mut producer, mut consumer) = audio_ring(8);
        producer.write(&[0.25, 0.75]);
        let base = Instant::now();
        let shared = ProgressShared::new(base);
        let mut state = CallbackState::new(48000);
        let mut callback_mono = [0.0; 2];
        assert_eq!(
            fill_output(
                &mut consumer,
                &mut callback_mono,
                &shared,
                &mut state,
                base,
                Some(std::time::Duration::ZERO)
            ),
            2
        );
        route_lane(&callback_mono, &mut stereo, 2, 1);
        assert_eq!(shared.progress_at(base).unwrap().consumed_samples, 2);
    }

    /// Before start / after stop there is no running stream: writes and
    /// progress both fail instead of feeding a disconnected ring.
    #[test]
    fn not_running_stream_rejects_writes_and_progress() {
        let (mut producer, _consumer) = audio_ring(64);
        assert!(write_capped(&mut producer, false, None, &[0.1; 4]).is_err());
        let progress = ProgressShared::new(Instant::now());
        assert!(write_capped(&mut producer, false, Some(&progress), &[0.1; 4]).is_err());
        assert!(running_progress(false, Some(&progress)).is_err());
        assert!(running_progress(true, None).is_err());
        assert_eq!(producer.overflow_count(), 0);
    }

    /// A running stream accepts at most its free space (a short count, not
    /// overflow); a failed stream or a dropped callback consumer fails.
    #[test]
    fn running_stream_caps_writes_and_fails_when_broken() {
        let (mut producer, consumer) = audio_ring(8);
        let progress = ProgressShared::new(Instant::now());
        assert_eq!(
            write_capped(&mut producer, true, Some(&progress), &[0.1; 20]).unwrap(),
            8
        );
        assert_eq!(
            write_capped(&mut producer, true, Some(&progress), &[0.1; 20]).unwrap(),
            0
        );
        assert_eq!(producer.overflow_count(), 0);
        progress.fail();
        assert!(write_capped(&mut producer, true, Some(&progress), &[0.1; 1]).is_err());
        let fresh = ProgressShared::new(Instant::now());
        assert_eq!(
            running_progress(true, Some(&fresh))
                .unwrap()
                .progress_at(Instant::now())
                .unwrap()
                .consumed_samples,
            0,
            "a new start's progress begins at zero"
        );
        drop(consumer);
        assert!(write_capped(&mut producer, true, Some(&fresh), &[0.1; 1]).is_err());
    }

    /// COP-304 AC2: one classifier for both directions. Only an xrun and a
    /// refused real-time promotion leave a stream running.
    #[test]
    fn terminal_stream_errors_are_all_but_xrun_and_realtime_denied() {
        use cpal::ErrorKind;
        for kind in [ErrorKind::Xrun, ErrorKind::RealtimeDenied] {
            assert!(!is_terminal_stream_error(kind), "{kind:?}");
        }
        for kind in [
            ErrorKind::DeviceNotAvailable,
            ErrorKind::DeviceChanged,
            ErrorKind::DeviceBusy,
            ErrorKind::StreamInvalidated,
            ErrorKind::BackendError,
            ErrorKind::Other,
        ] {
            assert!(is_terminal_stream_error(kind), "{kind:?}");
        }
    }

    const DEVICE_GONE: &str =
        "The requested audio device is not available. It may have been disconnected.";

    /// COP-304 AC2: the capture error callback records the first terminal
    /// error and ignores an xrun.
    #[test]
    fn input_error_callback_records_a_terminal_error_and_ignores_an_xrun() {
        let failure = Arc::new(StreamFailure::default());
        let mut callback = input_error_callback(failure.clone());
        callback(cpal::Error::new(cpal::ErrorKind::Xrun));
        assert_eq!(failure.reason(), None);
        callback(cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        assert_eq!(failure.reason(), Some(DEVICE_GONE));
        callback(cpal::Error::with_message(
            cpal::ErrorKind::BackendError,
            "second",
        ));
        assert_eq!(failure.reason(), Some(DEVICE_GONE), "the first error wins");
    }

    /// COP-304 AC2: the playback error callback fails progress only for a
    /// terminal kind.
    #[test]
    fn output_error_callback_fails_progress_only_on_a_terminal_error() {
        let progress = Arc::new(ProgressShared::new(Instant::now()));
        let mut callback = output_error_callback(progress.clone());
        callback(cpal::Error::new(cpal::ErrorKind::Xrun));
        assert!(!progress.is_failed());
        callback(cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        assert!(progress.is_failed());
    }

    /// COP-304 AC1: once the error callback recorded a terminal error, a
    /// running stream's read fails even with samples still buffered.
    #[test]
    fn capture_reads_fail_after_a_terminal_error() {
        let (mut producer, mut consumer) = audio_ring(64);
        assert_eq!(producer.write(&[0.1; 4]), 4);
        let failure = StreamFailure::default();
        failure.fail(&cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        let mut buf = [0.0; 8];
        let err = read_capture(&mut consumer, true, &failure, &mut buf).unwrap_err();
        assert_eq!(
            err.to_string(),
            format!("input stream failed: {DEVICE_GONE}")
        );
    }

    /// COP-304 AC1: a gone capture callback (dropped producer) drains what
    /// the ring holds, then fails.
    #[test]
    fn capture_reads_drain_then_fail_once_the_callback_is_gone() {
        let (mut producer, mut consumer) = audio_ring(64);
        assert_eq!(producer.write(&[0.1, 0.2, 0.3]), 3);
        drop(producer);
        let failure = StreamFailure::default();
        let mut buf = [0.0; 8];
        assert_eq!(
            read_capture(&mut consumer, true, &failure, &mut buf).unwrap(),
            3
        );
        assert_eq!(&buf[..3], &[0.1, 0.2, 0.3]);
        let err = read_capture(&mut consumer, true, &failure, &mut buf).unwrap_err();
        assert_eq!(err.to_string(), "input stream callback is gone");
    }

    /// COP-304 AC1: before `start` / after `stop`, and on a live but quiet
    /// stream, a read is an empty `Ok`, as before.
    #[test]
    fn capture_reads_before_start_or_on_a_quiet_stream_are_empty() {
        let mut buf = [0.0; 8];
        // The constructors' placeholder ring: its producer is already gone.
        let (_, mut placeholder) = audio_ring(64);
        let failure = StreamFailure::default();
        failure.fail(&cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        assert_eq!(
            read_capture(&mut placeholder, false, &failure, &mut buf).unwrap(),
            0
        );
        let (_producer, mut consumer) = audio_ring(64);
        let healthy = StreamFailure::default();
        assert_eq!(
            read_capture(&mut consumer, true, &healthy, &mut buf).unwrap(),
            0
        );
    }

    #[test]
    fn test_find_input_device_returns_none_for_nonexistent() {
        let result = find_input_device_by_name("NONEXISTENT_DEVICE_XYZ_12345");
        assert!(result.is_none());
    }

    #[test]
    fn test_find_output_device_returns_none_for_nonexistent() {
        let result = find_output_device_by_name("NONEXISTENT_DEVICE_XYZ_12345");
        assert!(result.is_none());
    }

    /// COP-343: a device with one mono f32 range, `min_rate..=max_rate`,
    /// in both directions. It opens no stream: the constructors under test
    /// only read its supported configs.
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    struct FakeDevice {
        min_rate: u32,
        max_rate: u32,
    }

    impl std::fmt::Display for FakeDevice {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "fake {}-{} Hz", self.min_rate, self.max_rate)
        }
    }

    impl FakeDevice {
        fn range(&self) -> cpal::SupportedStreamConfigRange {
            cpal::SupportedStreamConfigRange::new(
                1,
                self.min_rate,
                self.max_rate,
                cpal::SupportedBufferSize::Unknown,
                SampleFormat::F32,
            )
        }
    }

    /// A stream that never runs; `FakeDevice` never builds one.
    struct NoStream;

    impl StreamTrait for NoStream {
        fn play(&self) -> std::result::Result<(), cpal::Error> {
            Ok(())
        }

        fn pause(&self) -> std::result::Result<(), cpal::Error> {
            Ok(())
        }

        fn buffer_size(&self) -> std::result::Result<cpal::FrameCount, cpal::Error> {
            Ok(1024)
        }

        fn now(&self) -> cpal::StreamInstant {
            cpal::StreamInstant::ZERO
        }
    }

    impl DeviceTrait for FakeDevice {
        type SupportedInputConfigs = std::iter::Once<cpal::SupportedStreamConfigRange>;
        type SupportedOutputConfigs = std::iter::Once<cpal::SupportedStreamConfigRange>;
        type Stream = NoStream;

        fn description(&self) -> std::result::Result<cpal::DeviceDescription, cpal::Error> {
            Ok(cpal::DeviceDescriptionBuilder::new(self.to_string()).build())
        }

        fn id(&self) -> std::result::Result<cpal::DeviceId, cpal::Error> {
            Err(cpal::Error::new(cpal::ErrorKind::UnsupportedOperation))
        }

        fn supported_input_configs(
            &self,
        ) -> std::result::Result<Self::SupportedInputConfigs, cpal::Error> {
            Ok(std::iter::once(self.range()))
        }

        fn supported_output_configs(
            &self,
        ) -> std::result::Result<Self::SupportedOutputConfigs, cpal::Error> {
            Ok(std::iter::once(self.range()))
        }

        fn default_input_config(
            &self,
        ) -> std::result::Result<cpal::SupportedStreamConfig, cpal::Error> {
            Ok(self.range().with_max_sample_rate())
        }

        fn default_output_config(
            &self,
        ) -> std::result::Result<cpal::SupportedStreamConfig, cpal::Error> {
            Ok(self.range().with_max_sample_rate())
        }

        fn build_input_stream_raw<D, E>(
            &self,
            _config: StreamConfig,
            _sample_format: SampleFormat,
            _data_callback: D,
            _error_callback: E,
            _timeout: Option<std::time::Duration>,
        ) -> std::result::Result<Self::Stream, cpal::Error>
        where
            D: FnMut(&cpal::Data, &cpal::InputCallbackInfo) + Send + 'static,
            E: FnMut(cpal::Error) + Send + 'static,
        {
            Err(cpal::Error::new(cpal::ErrorKind::UnsupportedOperation))
        }

        fn build_output_stream_raw<D, E>(
            &self,
            _config: StreamConfig,
            _sample_format: SampleFormat,
            _data_callback: D,
            _error_callback: E,
            _timeout: Option<std::time::Duration>,
        ) -> std::result::Result<Self::Stream, cpal::Error>
        where
            D: FnMut(&mut cpal::Data, &cpal::OutputCallbackInfo) + Send + 'static,
            E: FnMut(cpal::Error) + Send + 'static,
        {
            Err(cpal::Error::new(cpal::ErrorKind::UnsupportedOperation))
        }
    }

    /// A `cpal::Device` on cpal's custom host whose only range is mono f32
    /// `min_rate..=max_rate`, so no sound card is needed.
    fn fake_device(min_rate: u32, max_rate: u32) -> cpal::Device {
        cpal::Device::from(cpal::platform::CustomDevice::from_device(FakeDevice {
            min_rate,
            max_rate,
        }))
    }

    /// COP-343: a source or sink reports the rate its stream runs at, which
    /// is the device's rate when the device lacks the requested one.
    #[test]
    fn constructors_report_the_rate_the_device_runs_at() {
        // AC1: a 44.1 kHz-only device asked for 48 kHz.
        let source = CpalSource::from_device(fake_device(44_100, 44_100), 48_000, 1024).unwrap();
        assert_eq!(source.sample_rate(), 44_100);
        assert_eq!(source.config.sample_rate, 44_100);
        let source =
            CpalSource::with_options(Some(fake_device(44_100, 44_100)), 48_000, 48_000, 1024, 0)
                .unwrap();
        assert_eq!(source.sample_rate(), 44_100);

        // AC2: the same for a sink.
        let sink = CpalSink::from_device(fake_device(44_100, 44_100), 48_000, 1024).unwrap();
        assert_eq!(sink.sample_rate(), 44_100);
        assert_eq!(sink.config.sample_rate, 44_100);
        let sink =
            CpalSink::with_options(Some(fake_device(44_100, 44_100)), 48_000, 48_000, 1024, 0)
                .unwrap();
        assert_eq!(sink.sample_rate(), 44_100);

        // AC3: a device that offers the requested rate runs at it.
        let source = CpalSource::from_device(fake_device(8_000, 96_000), 48_000, 1024).unwrap();
        assert_eq!(source.sample_rate(), 48_000);
        let sink = CpalSink::from_device(fake_device(8_000, 96_000), 48_000, 1024).unwrap();
        assert_eq!(sink.sample_rate(), 48_000);
    }
}
