//! Daemon configuration from TOML file.

pub use coppa_radio::band::FrequencyConfig;
use serde::{Deserialize, Serialize};
use sha2::Digest;
use std::ffi::{OsStr, OsString};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// File name `coppad` looks for when no config path is given (COP-49): the
/// first search candidate, relative to the working directory, and the file
/// name inside every config directory.
pub const CONFIG_FILE_NAME: &str = "coppad.toml";

/// System-wide config file, last in the Unix search order (COP-49). The same
/// path COP-48's systemd unit passes explicitly.
pub const SYSTEM_CONFIG_PATH: &str = "/etc/coppa/coppad.toml";

/// Top-level daemon configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DaemonConfig {
    /// Audio subsystem configuration.
    pub audio: AudioConfig,
    /// Radio control configuration.
    pub radio: RadioConfig,
    /// Host interface configuration.
    pub host: HostConfig,
    /// Engine configuration.
    pub engine: EngineSection,
    /// Busy-channel courtesy / station-ID / beacon-mode configuration
    /// (Phase 4 Task 3).
    pub station_id: StationIdConfig,
    /// Connected-session configuration (COP-69). Every other session
    /// parameter stays negotiated with the peer; this section holds the
    /// operator-side knobs.
    pub session: SessionConfig,
    /// Received-audio recording (COP-278): a WAV of what the receiver is fed
    /// plus a JSON-lines decode log. Off by default; restart-only.
    pub recording: RecordingConfig,
}

/// Audio configuration section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioConfig {
    /// Audio transport. TCI uses the radio's WebSocket stream.
    pub backend: AudioBackend,
    /// Input device name (empty = default).
    pub input_device: String,
    /// Output device name (empty = default).
    pub output_device: String,
    /// Exact host-specific CPAL input device ID (empty = use name or default).
    pub input_device_id: String,
    /// Exact host-specific CPAL output device ID (empty = use name or default).
    pub output_device_id: String,
    /// Zero-based input lane of a multichannel device.
    pub input_channel: u16,
    /// Zero-based output lane; all other output lanes are silent.
    pub output_channel: u16,
    /// Preferred hardware sample rate in Hz; the engine retains its profile rate.
    pub sample_rate: u32,
    /// Ring buffer size in samples; must be greater than 0.
    pub buffer_size: usize,
}

/// Audio transport selected at startup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum AudioBackend {
    #[default]
    Cpal,
    Tci,
}

/// Radio control configuration section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RadioConfig {
    /// PTT method/config string. Either a simple backend name --
    /// `"none"`, `"vox"`, `"rigctld"` -- for backward compatibility, or an
    /// extended `method:args` form for backends that need extra parameters:
    /// `"serial:/dev/ttyUSB0:dtr"`, `"serial:/dev/ttyUSB0:rts"`,
    /// `"gpio:pinctrl-bcm2711:17"` (or the deprecated sysfs `"gpio:529"`),
    /// `"cm108:/dev/hidraw0"`, `"cm108:/dev/hidraw0:4"`. See
    /// [`PttConfig::parse`].
    pub ptt_method: String,
    /// rigctld address (e.g., "127.0.0.1:4532").
    pub rigctld_address: String,
    /// Address of the SDR program's TCI WebSocket server.
    pub tci_address: Option<String>,
    /// Delay in ms after asserting PTT before transmitting audio. With the
    /// other delay, less than `max_tx_duration_s` x 1000 (COP-321).
    pub ptt_pre_delay_ms: u64,
    /// Delay in ms after audio ends before releasing PTT. With the other
    /// delay, less than `max_tx_duration_s` x 1000 (COP-321).
    pub ptt_tail_delay_ms: u64,
    /// Maximum TX duration in seconds before forced PTT unkey (safety),
    /// 1-3600 (COP-321).
    pub max_tx_duration_s: u64,
    /// Minimum time in ms between the end of a frame this station decodes and
    /// this station keying PTT (half-duplex RX->TX turnaround, COP-60). The
    /// sender stays keyed for its own `ptt_tail_delay_ms` (or its rig's VOX
    /// hang time) after its last sample and cannot hear a reply sent sooner,
    /// so this must exceed that plus the peer rig's TX->RX switching time.
    /// `0` disables the guard.
    pub turnaround_ms: u64,
    /// COP-40: explicit operating (dial) frequency in Hz, a frequency source
    /// for the HF/VHF wideband gate. Only wideband (VHF) profiles need one;
    /// see [`RadioConfig::frequency_config`].
    pub frequency_hz: Option<u64>,
    /// COP-40: amateur band label (`"160m"`..`"23cm"`), a frequency source
    /// for the HF/VHF wideband gate when the exact dial frequency is not
    /// stated.
    pub band: Option<String>,
    /// COP-31: spawn the PTT guardian for rigctld, GPIO and CM108 PTT (see
    /// `ptt_guardian`): a helper process that releases PTT if coppad dies
    /// while transmitting. Ignored for `none`, `vox` and serial PTT.
    pub ptt_guardian: bool,
    /// COP-52: active-low PTT line: TX drives the line low, RX drives it
    /// high. Applies to gpio and cm108 PTT. With serial PTT coppad refuses
    /// to start (see [`RadioConfig::ptt_invert_error`]); for the other
    /// methods it has no effect and coppad logs a warning (see
    /// [`RadioConfig::ptt_invert_warning`]).
    pub ptt_invert: bool,
    /// COP-84: let a VARA command-port client set the rig's frequency
    /// (`FREQ <hz>`) or mode (`MODE <name>`) through rigctld. Off by default:
    /// the command port is unauthenticated and any web page can send it a
    /// line (`docs/LIMITATIONS.md`), so a drive-by set would retune the rig.
    /// Reading the frequency and mode (`FREQ`, `MODE`) works without it.
    pub host_rig_control: bool,
}

/// Which serial control line a `PttConfig::Serial` should drive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttSerialLine {
    Dtr,
    Rts,
}

/// Parsed form of [`RadioConfig::ptt_method`] -- which PTT backend to
/// construct, and any backend-specific parameters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PttConfig {
    /// No PTT control. Only reachable via an explicit `"none"` (or blank)
    /// config string -- an unrecognized string is a parse error instead, so
    /// a typo never silently falls back to no PTT.
    None,
    Vox,
    Rigctld,
    Tci,
    Serial {
        port: String,
        line: PttSerialLine,
    },
    Gpio {
        line: GpioLine,
    },
    /// COP-52: CM108/CM119 HID GPIO PTT through a Linux hidraw node.
    Cm108 {
        device: String,
        /// The chip's GPIO pin wired to PTT, 1 to 8.
        gpio: u8,
    },
}

/// Which GPIO line `ptt_method = "gpio:..."` names (COP-85).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GpioLine {
    /// `gpio:<number>`: a kernel sysfs GPIO number, driven through the
    /// deprecated `/sys/class/gpio` interface.
    Sysfs(u32),
    /// `gpio:<chip>:<line>`: a line offset on a GPIO character device. The
    /// chip is a path (`/dev/gpiochip0`), a name (`gpiochip0`) or a label
    /// (`pinctrl-bcm2711`).
    Chardev { chip: String, line: u32 },
}

impl std::fmt::Display for GpioLine {
    /// `pinctrl-bcm2711:17`, or `529 (sysfs)` for the old form.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GpioLine::Sysfs(number) => write!(f, "{number} (sysfs)"),
            GpioLine::Chardev { chip, line } => write!(f, "{chip}:{line}"),
        }
    }
}

/// The GPIO form every `gpio` parse error points at.
const GPIO_EXPECTED: &str =
    "expected \"gpio:<chip>:<line>\", for example \"gpio:pinctrl-bcm2711:17\"";

impl GpioLine {
    /// Parse the part of `ptt_method` after `gpio:`. `whole` is the full
    /// config string, quoted in errors.
    fn parse(arg: &str, whole: &str) -> Result<Self, PttConfigError> {
        let fail = |what: &str| {
            Err(PttConfigError(format!(
                "gpio PTT config {whole:?} {what}; {GPIO_EXPECTED}"
            )))
        };
        match arg.rsplit_once(':') {
            None if arg.is_empty() => fail("is missing the chip and line"),
            None => match arg.parse() {
                Ok(number) => Ok(GpioLine::Sysfs(number)),
                Err(_) => fail("has no line number"),
            },
            Some(("", _)) => fail("is missing the chip"),
            Some((_, "")) => fail("is missing the line"),
            Some((chip, line)) => match line.parse() {
                Ok(line) => Ok(GpioLine::Chardev {
                    chip: chip.to_string(),
                    line,
                }),
                Err(_) => fail("has a line that is not a number"),
            },
        }
    }
}

impl PttConfig {
    /// Parse a `ptt_method` config string.
    ///
    /// Backward-compatible with the pre-Phase-4 flat values (`"none"`,
    /// `"vox"`, `"rigctld"`); `"serial"`/`"gpio"`/`"cm108"` require the
    /// extended `method:args` syntax since they need extra parameters.
    ///
    /// `cm108:<hidraw-path>[:<gpio 1-8>]` splits on the last colon, as
    /// `serial:` does: a trailing `:<gpio>` is the pin (default
    /// [`coppa_radio::ptt_cm108::DEFAULT_GPIO`]), so a path that contains a
    /// colon must give the pin explicitly.
    pub fn parse(s: &str) -> Result<Self, PttConfigError> {
        let trimmed = s.trim();
        let (method, rest) = match trimmed.split_once(':') {
            Some((m, r)) => (m, Some(r)),
            None => (trimmed, None),
        };

        match (method.to_ascii_lowercase().as_str(), rest) {
            ("" | "none", None) => Ok(PttConfig::None),
            ("vox", None) => Ok(PttConfig::Vox),
            ("rigctld", None) => Ok(PttConfig::Rigctld),
            ("tci", None) => Ok(PttConfig::Tci),
            ("serial", Some(rest)) => {
                let (port, line) = rest.rsplit_once(':').ok_or_else(|| {
                    PttConfigError(format!(
                        "serial PTT config {s:?} is missing the line; expected \
                         \"serial:<port>:<dtr|rts>\""
                    ))
                })?;
                let line = match line.to_ascii_lowercase().as_str() {
                    "dtr" => PttSerialLine::Dtr,
                    "rts" => PttSerialLine::Rts,
                    other => {
                        return Err(PttConfigError(format!(
                            "unknown serial PTT line {other:?} in {s:?}; expected \"dtr\" or \"rts\""
                        )));
                    }
                };
                if port.is_empty() {
                    return Err(PttConfigError(format!(
                        "serial PTT config {s:?} is missing the port; expected \
                         \"serial:<port>:<dtr|rts>\""
                    )));
                }
                Ok(PttConfig::Serial {
                    port: port.to_string(),
                    line,
                })
            }
            ("gpio", Some(arg)) => Ok(PttConfig::Gpio {
                line: GpioLine::parse(arg, s)?,
            }),
            ("cm108", Some(rest)) => {
                let (device, gpio) = match rest.rsplit_once(':') {
                    Some((device, gpio)) => {
                        let digits = !gpio.is_empty() && gpio.bytes().all(|b| b.is_ascii_digit());
                        match gpio.parse::<u8>() {
                            Ok(n) if digits && (1..=8).contains(&n) => (device, n),
                            _ => {
                                return Err(PttConfigError(format!(
                                    "invalid CM108 GPIO {gpio:?} in {s:?}; expected a number \
                                     from 1 to 8 (most interfaces use 3)"
                                )));
                            }
                        }
                    }
                    None => (rest, coppa_radio::ptt_cm108::DEFAULT_GPIO),
                };
                if device.is_empty() {
                    return Err(PttConfigError(format!(
                        "cm108 PTT config {s:?} is missing the device; expected \
                         \"cm108:<hidraw-path>[:<gpio 1-8>]\""
                    )));
                }
                Ok(PttConfig::Cm108 {
                    device: device.to_string(),
                    gpio,
                })
            }
            _ => Err(PttConfigError(format!(
                "unknown PTT method {s:?}; expected one of \"none\", \"vox\", \"rigctld\", \"tci\", \
                 \"serial:<port>:<dtr|rts>\", \"gpio:<chip>:<line>\", \
                 \"cm108:<hidraw-path>[:<gpio 1-8>]\""
            ))),
        }
    }

    /// COP-52: whether `[radio] ptt_invert` changes this backend: true for
    /// the methods that drive a PTT line (serial, gpio, cm108).
    pub fn applies_ptt_invert(&self) -> bool {
        matches!(
            self,
            PttConfig::Serial { .. } | PttConfig::Gpio { .. } | PttConfig::Cm108 { .. }
        )
    }
}

/// A `ptt_method` config string failed to parse. `Display`s a
/// human-readable, actionable message suitable for a hard daemon-startup
/// error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PttConfigError(String);

impl std::fmt::Display for PttConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for PttConfigError {}

impl RadioConfig {
    /// Normalized, non-TLS TCI address.
    pub fn tci_url(&self) -> Result<String, String> {
        let address = self.tci_address.as_deref().unwrap_or("").trim();
        if address.starts_with("wss://") {
            return Err(format!(
                "[radio] tci_address = {address:?} uses TLS, which coppad's TCI client does not support; use ws://host:port or host:port"
            ));
        }
        let url = if address.starts_with("ws://") {
            address.to_string()
        } else {
            format!("ws://{address}")
        };
        let authority = url
            .strip_prefix("ws://")
            .unwrap_or("")
            .split('/')
            .next()
            .unwrap_or("");
        if authority
            .rsplit_once(':')
            .is_none_or(|(host, port)| host.is_empty() || port.parse::<u16>().is_err())
        {
            return Err(format!(
                "[radio] tci_address = {address:?} is not host:port or a ws:// URL"
            ));
        }
        Ok(url)
    }
    /// Parse [`Self::ptt_method`] into a [`PttConfig`].
    pub fn ptt_config(&self) -> Result<PttConfig, PttConfigError> {
        PttConfig::parse(&self.ptt_method)
    }

    /// COP-52: the warning to log when `ptt_invert = true` is set with a
    /// method it does not apply to (`none`, `vox`, `rigctld`). `None` when the
    /// key is off, applies, or `ptt_method` does not parse (that error is
    /// reported on its own).
    pub fn ptt_invert_warning(&self) -> Option<String> {
        if !self.ptt_invert {
            return None;
        }
        match self.ptt_config() {
            Ok(ptt) if !ptt.applies_ptt_invert() => Some(format!(
                "[radio] ptt_invert = true has no effect with ptt_method {:?}; it applies to \
                 gpio and cm108 PTT",
                self.ptt_method
            )),
            _ => None,
        }
    }

    /// COP-144 (owner decision, option A): the startup error for
    /// `ptt_invert = true` with serial PTT. Inverted serial PTT holds DTR or
    /// RTS asserted for RX, and the operating system deasserts both lines when
    /// the port closes, so after coppad exits, by any path, an active-low rig
    /// sits keyed. `None` for every other combination, or when `ptt_method`
    /// does not parse (that error is reported on its own).
    pub fn ptt_invert_error(&self) -> Option<String> {
        if !self.ptt_invert {
            return None;
        }
        match self.ptt_config() {
            Ok(PttConfig::Serial { .. }) => Some(format!(
                "[radio] ptt_invert = true is refused with ptt_method {:?}: inverted serial PTT \
                 holds the line asserted for receive, and the operating system deasserts it \
                 when the port closes, so an active-low rig would be left keyed after coppad \
                 exits; use gpio or cm108 PTT for an active-low line",
                self.ptt_method
            )),
            _ => None,
        }
    }

    /// Validate [`Self::frequency_hz`] and [`Self::band`] into the stated
    /// frequency source the wideband gate reads. A typo'd band label, a zero
    /// or implausible frequency, or a frequency outside the stated band is an
    /// error (a typo never silently falls back to "no source").
    pub fn frequency_config(&self) -> Result<FrequencyConfig, String> {
        FrequencyConfig::parse(
            self.frequency_hz,
            self.band.as_deref(),
            "[radio] frequency_hz",
            "[radio] band",
        )
    }

    /// COP-60: the startup warning for a turnaround that cannot outlast a
    /// peer configured like this station. The peer's tail is unknown here,
    /// so this station's own `ptt_tail_delay_ms` stands in for it, and a
    /// short value only warns: asymmetric setups are legitimate. A long
    /// turnaround costs throughput but never collides, so it never warns.
    pub fn turnaround_warning(&self) -> Option<String> {
        (self.turnaround_ms <= self.ptt_tail_delay_ms).then(|| {
            format!(
                "[radio] turnaround_ms ({}) does not exceed ptt_tail_delay_ms ({}); \
                 a peer configured like this station will still be keyed when \
                 this station answers",
                self.turnaround_ms, self.ptt_tail_delay_ms
            )
        })
    }
}

/// A shared secret read from the config file. Never log the value; `Debug`
/// redacts it (COP-53).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SecretToken(String);

impl SecretToken {
    /// The secret itself, for the one place that must compare it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for SecretToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SecretToken(<redacted>)")
    }
}

/// Host interface configuration section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct HostConfig {
    /// Address the host servers bind to. Defaults to "127.0.0.1" (loopback only).
    /// The VARA-style, ARDOP and OFDM KISS ports always use it; the WebSocket
    /// listener uses it unless `websocket_bind_address` is set.
    ///
    /// WARNING: binding to a non-loopback address (e.g. "0.0.0.0") exposes the
    /// VARA-style, ARDOP and KISS ports, which have no authentication and can key a
    /// transmitter, to anyone who can reach this host. The WebSocket port needs
    /// `websocket_token`, but over `ws://` the token crosses the network in
    /// clear text. Only change this on a trusted, firewalled network.
    pub bind_address: String,
    /// COP-303: address for the WebSocket listener alone (the operator page,
    /// `/ws` and `/health`), in the same syntax as `bind_address`. Unset (the
    /// default), the listener uses `bind_address`. Setting it, for example to
    /// "0.0.0.0", lets a phone on the LAN reach the dashboard while the
    /// unauthenticated host-program ports stay on `bind_address`. The token
    /// still crosses the network in clear text over `ws://`. Restart-only.
    pub websocket_bind_address: Option<String>,
    /// Enable VARA-style TCP control interface (not RF/waveform-compatible with VARA).
    pub vara_enabled: bool,
    /// VARA command port.
    pub vara_command_port: u16,
    /// VARA data port.
    pub vara_data_port: u16,
    /// COP-97: enable the ARDOP TNC host interface (command + data TCP
    /// ports). A host *protocol* interface: over the air coppa speaks
    /// coppa, so both ends of a session run coppa. Like the VARA ports,
    /// there is no token — any local process can key the transmitter
    /// through it (see docs/ARDOP.md).
    pub ardop_enabled: bool,
    /// COP-97: ARDOP command port. ARDOP clients derive the data port as
    /// command port + 1, so keep that relationship if you change it.
    pub ardop_command_port: u16,
    /// COP-97: ARDOP data port (the ARDOP convention is command port + 1).
    pub ardop_data_port: u16,
    /// COP-138: enable broadcast KISS datagrams on the OFDM modem.
    /// No authentication; any client can key TX. See docs/RETICULUM.md.
    pub kiss_enabled: bool,
    /// TCP port for the OFDM KISS datagram interface.
    pub kiss_port: u16,
    /// Enable WebSocket interface.
    pub websocket_enabled: bool,
    /// WebSocket port.
    pub websocket_port: u16,
    /// COP-53: shared secret every WebSocket handshake must present, as
    /// `Authorization: Bearer <token>` or a `token` query parameter. Required
    /// when `websocket_enabled` is true, whatever `bind_address` is: 16 or
    /// more characters from `A-Z a-z 0-9 - . _ ~`. Keep the config file
    /// readable only by the account running `coppad`.
    pub websocket_token: Option<SecretToken>,
    /// COP-53: exact browser origins (`scheme://host[:port]`) allowed to open
    /// the WebSocket. Empty (the default) refuses every web page; scripts that
    /// send no `Origin` header need only the token.
    pub websocket_allowed_origins: Vec<String>,
    /// COP-176: also allow a browser page whose origin is the IP address and
    /// port this connection reached, for example `http://192.168.1.40:8400`
    /// when a phone opens the dashboard by the address its Wi-Fi gave this
    /// host. Host names never match this rule, so DNS rebinding cannot use it;
    /// `https` never matches; the token is still required. Off by default.
    /// Restart-only.
    #[serde(default)]
    pub websocket_allow_address_origin: bool,
    /// COP-140: advertise this daemon on the local network over mDNS as
    /// `coppad.local`, with one `_coppa._tcp` service for the WebSocket port
    /// (the operator page at `/` and the health check at `/health`), and
    /// nothing else. Needs a build with the `mdns` feature,
    /// `websocket_enabled = true`, and a WebSocket bind address
    /// (`websocket_bind_address`, else `bind_address`) other hosts can reach.
    pub mdns_enabled: bool,
    /// Allow data-port and WebSocket host data to transmit without an established
    /// session. Off by default; intended for sessionless bench rigs. Enabling it
    /// lets any data-port client key the transmitter.
    pub sessionless_tx_enabled: bool,
    /// COP-270: answer inbound calls from startup, as if a host had sent
    /// `LISTEN ON`. Calls are answered only while a callsign is set
    /// (`[engine] callsign` or a host's `MYCALL`). A host or the dashboard
    /// can still turn listening on or off; that choice lasts until coppad
    /// restarts. Restart-only: a reload keeps the running value.
    pub listen_on_start: bool,
}

/// Engine configuration section.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineSection {
    /// Operational profile name.
    pub profile: String,
    /// Station callsign. Required to transmit at all (COP-37): while it is
    /// empty (the default) or invalid, the daemon still starts and receives,
    /// but refuses every transmission, logging why, until a valid callsign
    /// is set here or by a command-port `MYCALL`. The station-ID timer and
    /// beacon mode (Phase 4 Task 3) also stay off without one, regardless of
    /// their interval settings.
    pub callsign: String,
    /// Optional free-text Maidenhead grid locator (e.g. "FN20"), included in
    /// the station-ID/beacon payload alongside the callsign when set. No
    /// validation beyond being a plain string -- this is an operator-supplied
    /// field, not a parsed/validated grid square.
    pub grid: Option<String>,
    /// Enable selective-repeat ARQ for sessionless traffic (raw data-port or
    /// WebSocket bytes sent with `[host] sessionless_tx_enabled`). Data inside a
    /// connected session is always acknowledged and retransmitted (COP-38),
    /// whatever this is set to.
    pub arq_enabled: bool,
    /// Frames between `coppa_ml::RateLoop` active overshoot probes (see
    /// `RateLoop::with_probing`). `0` (the default) disables probing entirely --
    /// an explicit opt-in. Only takes effect when `arq_enabled` is also
    /// `true` -- probing needs the ARQ ACK/timeout feedback loop to attribute a
    /// probe's outcome.
    pub rate_loop_probe_interval: u32,
    /// Index-steps up the speed-level ladder a probe reaches for (see
    /// `RateLoop::with_probing`'s `probe_offset`). Ignored when
    /// `rate_loop_probe_interval == 0`.
    pub rate_loop_probe_offset: usize,
    /// Enable `coppa_ml::CpGate`'s live spread-gated short-CP recommendation.
    /// `false` (the default) is an explicit opt-in, matching
    /// `rate_loop_probe_interval`'s convention. When enabled, every fully
    /// decoded frame's measured delay spread feeds a live `CpGate`, and its
    /// current recommendation is exposed via the WebSocket `status` reply's
    /// `short_cp_ok` field. **This does NOT switch the engine's CP profile
    /// automatically** -- it is measurement/telemetry only; actually
    /// switching `CoppaProfile` mid-session needs the peer-negotiation
    /// handshake in `coppa_protocol::cp_negotiator`, gated separately by
    /// `cp_negotiation_enabled` (see that field's own doc).
    ///
    /// Reverse cross-reference (COP-2): `cp_negotiation_enabled` has no
    /// **proposer** without this flag. The only code that can send a `Propose`
    /// lives inside this gate, so with this off a negotiation-enabled station
    /// can only ever *answer* a peer -- never start one.
    pub cp_gate_enabled: bool,
    /// Enable the CP-switch peer-negotiation handshake (see
    /// `coppa_protocol::cp_negotiator`). `false` (the
    /// default) is an explicit opt-in, matching `cp_gate_enabled`'s and
    /// `rate_loop_probe_interval`'s convention exactly.
    ///
    /// **Turning live CP negotiation on is a conjunction of THREE flags, not
    /// this one** (COP-2 -- promoted from a parenthetical, because reading it
    /// as one flag is the mistake this doc exists to prevent):
    ///
    /// - `cp_negotiation_enabled` gates *acting on* the handshake at all: the
    ///   inbound `TransportType::CpControl` dispatch (`handle_cp_control`), the
    ///   CP-control retransmit loop, and `drive_cp_negotiation`'s give-up
    ///   triggers (COP-1's G1-G4).
    /// - `cp_gate_enabled` gates the only code that can *initiate* one. With it
    ///   off, `CpGate::observe` is never called, so its recommendation can
    ///   never transition and the propose block is structurally unreachable.
    /// - `arq_enabled` gates both the inbound `TransportPdu` parse (the sole
    ///   route to any CpControl PDU) and, redundantly, the propose itself.
    ///   CP-control traffic rides its own dedicated `ArqTx`/`ArqRx` pair, but
    ///   those paths are gated on `arq_enabled` for consistency with the rest
    ///   of this daemon's reliable-delivery machinery.
    ///
    /// So: **this flag alone is never a proposer** without `cp_gate_enabled`,
    /// and **only ever a responder** once `arq_enabled` is on -- a real,
    /// asymmetric behavior change worth deliberate thought, since a peer can
    /// then talk this station onto short CP without it ever asking. Enforced,
    /// not merely documented, by `coppa-daemon/src/event_loop.rs`'s
    /// `cp_negotiation_enabled_alone_never_initiates_without_cp_gate` (which
    /// asserts both halves) and by `test_cp_negotiation_requires_two_more_flags_by_default`
    /// below.
    ///
    /// With all three off (the shipped default) this subsystem is **structurally
    /// unreachable**, and the flag that makes it so is `arq_enabled` -- not this
    /// one. `check_arq_retransmits` returns at
    /// `crates/coppa-daemon/src/event_loop.rs:1715-1717` on `!arq_enabled`, which is
    /// *before* both the CP-control retransmit block (`:1814`) and the sole
    /// production call to `drive_cp_negotiation` (`:1873`). So on the shipped
    /// default neither COP-1's G1-G4 give-up triggers nor COP-2's desync canary run
    /// at all -- not "run on empty state and return immediately", which is what this
    /// paragraph used to claim. The whole residual cost is the one `bool` read in
    /// `check_arq_retransmits`, and nothing reaches the air.
    ///
    /// The per-tick cost only becomes "a couple of field reads" once `arq_enabled`
    /// *and* this flag are on; that is the condition under which the canary's own
    /// cost note should be read.
    ///
    /// Both stations must set `arq_enabled` and this flag locally: there is no
    /// peer-capability negotiation (see the design doc's "disjoint subsystems"
    /// finding for why), and a station with `cp_negotiation_enabled` off simply
    /// never proposes or acts on `TransportType::CpControl` PDUs.
    ///
    /// Review finding: `cp_gate_enabled` is NOT part of that "both stations"
    /// requirement — it is what makes a station INITIATE a proposal (its
    /// recommendation drives the propose decision). A station with only
    /// `arq_enabled` + this flag on (`cp_gate_enabled` off) still correctly
    /// RESPONDS to a peer's proposal and completes the handshake — see
    /// `cp_negotiation_enabled_alone_never_initiates_without_cp_gate`, which
    /// proves exactly that "alone" case. So an asymmetric deployment is valid:
    /// only the station that should ever initiate needs `cp_gate_enabled` too;
    /// a responder-only station should leave it off.
    pub cp_negotiation_enabled: bool,
}

/// Busy-channel courtesy / station-ID timer / beacon-mode configuration
/// (Phase 4 Task 3). All three sub-features are off by default (see each
/// field's doc); the station-ID timer and beacon mode additionally require
/// `[engine] callsign` to be set (see `EngineSection::callsign`'s doc) --
/// there is no meaningful "identify" or "beacon" transmission without one.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StationIdConfig {
    /// Busy-channel gate: once a TX request finds the channel busy (via
    /// `coppa_ml::BusyGate`), the poll interval (ms) used while waiting for
    /// it to clear. `0` (the default) disables the busy-channel gate
    /// entirely -- TX proceeds immediately regardless of busy state, exactly
    /// as before this feature existed. When non-zero, a TX request that
    /// finds the channel busy is deferred until it reads clear, followed by
    /// a randomized 0.5-2s courtesy holdoff (so multiple deferred stations
    /// don't all key up in the same instant) before actually transmitting.
    /// Does NOT add any delay to a TX request when the channel is already
    /// clear at request time.
    pub busy_hold_ms: u64,
    /// Station-ID timer: minimum interval (seconds) between automatic ID
    /// transmissions. Defaults to 540 (9 minutes) -- FCC Part 97.119 requires
    /// identification at least every 10 minutes; 9 minutes leaves margin
    /// against clock/scheduling jitter. Only fires if `[engine] callsign` is
    /// set. The first transmission after startup always carries an ID
    /// (COP-61); after that, one is prepended to the next outgoing
    /// transmission once this interval has passed. An ID is never sent
    /// standalone on a bare timer -- an idle station never needs to
    /// identify. `0` turns automatic ID off, first transmission included.
    /// Note this default alone does NOT enable the feature: with
    /// the default empty callsign, no ID is ever sent regardless of this
    /// value (see `EngineSection::callsign`'s doc) -- this is why "ID timer
    /// off by default" and "id_interval_secs defaults to the FCC-safe 540"
    /// are both true simultaneously.
    pub id_interval_secs: u64,
    /// Beacon mode: interval (seconds) between automatic standalone beacon
    /// transmissions (sent whenever the channel reads clear at the interval
    /// tick; skipped -- not deferred -- if busy, and retried on the next
    /// tick). `0` (the default) disables beacon mode. Also requires
    /// `[engine] callsign` to be set.
    pub beacon_interval_secs: u64,
    /// COP-84: Morse (CW) ID keyed right after the DISCONNECT frame of each
    /// session this station ends, in the same keyed interval. `"host"` (the
    /// default) leaves it off until a host sends `CWID ON` (VARA) or
    /// `CWID TRUE` (ARDOP); `"always"` and `"never"` lock it on or off
    /// against hosts. Needs `[engine] callsign` (or a host's `MYCALL`).
    pub cwid: CwIdPolicy,
    /// COP-84: CW ID speed in words per minute (PARIS timing), 10-20,
    /// default 20. 47 CFR 97.119(b)(1) caps an automatic CW ID at 20 WPM.
    /// Checked by run mode ([`DaemonConfig::check_station_id`]).
    pub cwid_wpm: u32,
}

/// COP-84: who decides whether a CW ID follows each session this station
/// ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CwIdPolicy {
    /// Off until a host sends `CWID ON`; hosts may turn it on and off.
    #[default]
    Host,
    /// On; a host's `CWID OFF` is refused.
    Always,
    /// Off; a host's `CWID ON` is refused.
    Never,
}

impl CwIdPolicy {
    /// The config spelling, as `[station_id] cwid` takes it.
    pub fn as_str(self) -> &'static str {
        match self {
            CwIdPolicy::Host => "host",
            CwIdPolicy::Always => "always",
            CwIdPolicy::Never => "never",
        }
    }
}

/// COP-84: slowest `[station_id] cwid_wpm` run mode accepts.
pub const MIN_CWID_WPM: u32 = 10;
/// COP-84: fastest `[station_id] cwid_wpm` run mode accepts; 47 CFR
/// 97.119(b)(1) caps an automatic CW ID at 20 WPM.
pub const MAX_CWID_WPM: u32 = 20;

/// Connected-session erasure protection policy (SPEC section 22).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FadeProtection {
    Off,
    #[default]
    Accept,
    Request,
}

impl FadeProtection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Accept => "accept",
            Self::Request => "request",
        }
    }
}

/// Connected-session codeword cap and negotiated fade-protection policy.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionConfig {
    /// Cap on LDPC codewords per session data frame (1-8, default 8).
    ///
    /// `8` makes an 8x larger frame: at the daemon-default level 2 that is
    /// ~9.5 s of continuous keyed airtime per frame, so operators on shared
    /// channels can bound it. Only takes effect between peers that both
    /// advertise the `multi_frame_ack` capability; a mixed-version pair runs
    /// 1-codeword frames exactly as before regardless of this value.
    pub max_codewords_per_frame: u8,
    /// Request, accept, or disable the negotiated RS(12,6) session mode.
    #[serde(deserialize_with = "deserialize_fade_protection")]
    pub fade_protection: FadeProtection,
    /// COP-305: let a connected session change its speed level with the
    /// channel, from the recommendation the peer puts on every session ACK.
    /// Off by default: the COP-368 bench run did not pass Decision D8
    /// (BENCHMARKS.md). A pinned level still wins. Restart-only: not in
    /// [`RELOADABLE_KEYS`].
    pub adaptive_speed_level: bool,
}

fn deserialize_fade_protection<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<FadeProtection, D::Error> {
    let value = String::deserialize(deserializer)?;
    match value.as_str() {
        "off" => Ok(FadeProtection::Off),
        "accept" => Ok(FadeProtection::Accept),
        "request" => Ok(FadeProtection::Request),
        _ => Err(serde::de::Error::custom(format!(
            "invalid [session] fade_protection ({value:?}); must be one of \"off\", \"accept\", \"request\""
        ))),
    }
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            max_codewords_per_frame: 8,
            fade_protection: FadeProtection::Accept,
            adaptive_speed_level: false,
        }
    }
}

impl SessionConfig {
    /// Validate the codeword cap, naming the key on failure. The wire field
    /// is 4 bits and the codec's design cap is `MAX_CODEWORDS = 8`, so
    /// anything outside 1..=8 can never be encoded.
    pub fn check(&self) -> Result<(), String> {
        if !(1..=8).contains(&self.max_codewords_per_frame) {
            return Err(format!(
                "invalid [session] max_codewords_per_frame ({}); must be 1..=8",
                self.max_codewords_per_frame
            ));
        }
        Ok(())
    }
}

/// COP-278: the `[recording]` section. Records exactly what the receiver is
/// fed (engine rate, mono, 16-bit WAV) plus a JSON-lines decode log with the
/// same name, written by [`crate::recording::Recorder`]. Every key needs a
/// restart (none is in [`RELOADABLE_KEYS`]); run mode checks the section with
/// [`DaemonConfig::check_recording`] whether or not it is enabled.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RecordingConfig {
    /// Record received audio and the decode log. Off by default.
    pub enabled: bool,
    /// Absolute path of the recordings directory. coppad creates it (mode
    /// 700 on Unix) when it is missing and leaves an existing one as it is.
    /// Must be set when `enabled = true`.
    pub directory: String,
    /// Upper bound on all recordings in `directory`, in decimal megabytes
    /// (1 MB = 1,000,000 bytes), counting both files of every pair. The
    /// oldest pairs are deleted first, and only files coppad named itself.
    /// One pair is at most half of this. At least 1.
    pub max_total_mb: u64,
    /// Start a new pair after this many minutes of audio (1-60). A pair also
    /// ends when a connected session ends.
    pub max_file_minutes: u32,
}

/// COP-278: the longest `[recording] max_file_minutes` run mode accepts.
pub const MAX_RECORDING_FILE_MINUTES: u32 = 60;

/// COP-321: shortest `[radio] max_tx_duration_s` run mode accepts. A zero
/// limit cancels every transmission the moment PTT is keyed.
pub const MIN_MAX_TX_DURATION_S: u64 = 1;
/// COP-321: longest `[radio] max_tx_duration_s` run mode accepts. It keeps
/// the event loop's keyed-interval deadline arithmetic far from overflow.
pub const MAX_MAX_TX_DURATION_S: u64 = 3600;
/// Default station key-down limit shared by coppad and the CLI.
pub const DEFAULT_MAX_TX_DURATION_S: u64 = 30;

/// Failure of the shared PTT timing rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PttTimingError {
    /// The key-down limit is outside the supported range.
    LimitOutOfRange,
    /// The two silent delays fill or exceed the limit.
    DelaysFillLimit { delays_ms: u64, limit_ms: u64 },
}

/// Validate PTT timing at daemon startup/reload and before CLI keying.
pub fn check_ptt_timing(
    max_tx_duration_s: u64,
    lead_ms: u64,
    tail_ms: u64,
) -> Result<(), PttTimingError> {
    if !(MIN_MAX_TX_DURATION_S..=MAX_MAX_TX_DURATION_S).contains(&max_tx_duration_s) {
        return Err(PttTimingError::LimitOutOfRange);
    }
    let delays_ms = lead_ms.saturating_add(tail_ms);
    let limit_ms = max_tx_duration_s * 1000;
    if delays_ms >= limit_ms {
        return Err(PttTimingError::DelaysFillLimit {
            delays_ms,
            limit_ms,
        });
    }
    Ok(())
}

impl Default for RecordingConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            directory: String::new(),
            max_total_mb: 1000,
            max_file_minutes: 10,
        }
    }
}

// Sub-structs have non-trivial defaults (custom port numbers, strings, etc.),
// so we keep explicit Default impls rather than deriving.
#[allow(clippy::derivable_impls)]
impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            audio: AudioConfig::default(),
            radio: RadioConfig::default(),
            host: HostConfig::default(),
            engine: EngineSection::default(),
            station_id: StationIdConfig::default(),
            session: SessionConfig::default(),
            recording: RecordingConfig::default(),
        }
    }
}

impl Default for AudioConfig {
    fn default() -> Self {
        Self {
            backend: AudioBackend::Cpal,
            input_device: String::new(),
            output_device: String::new(),
            input_device_id: String::new(),
            output_device_id: String::new(),
            input_channel: 0,
            output_channel: 0,
            sample_rate: 48_000,
            buffer_size: 8192,
        }
    }
}

impl Default for RadioConfig {
    fn default() -> Self {
        Self {
            ptt_method: "none".to_string(),
            rigctld_address: "127.0.0.1:4532".to_string(),
            tci_address: None,
            ptt_pre_delay_ms: 50,
            ptt_tail_delay_ms: 200,
            max_tx_duration_s: DEFAULT_MAX_TX_DURATION_S,
            turnaround_ms: 500,
            frequency_hz: None,
            band: None,
            ptt_guardian: true,
            ptt_invert: false,
            host_rig_control: false,
        }
    }
}

impl HostConfig {
    /// COP-303: the config key the WebSocket listener's address comes from,
    /// and that address: `websocket_bind_address` when it is set, else the
    /// shared `bind_address`.
    pub fn websocket_bind_setting(&self) -> (&'static str, &str) {
        match &self.websocket_bind_address {
            Some(address) => ("websocket_bind_address", address),
            None => ("bind_address", &self.bind_address),
        }
    }
}

impl Default for HostConfig {
    fn default() -> Self {
        Self {
            bind_address: "127.0.0.1".to_string(),
            websocket_bind_address: None,
            vara_enabled: false,
            vara_command_port: 8300,
            vara_data_port: 8301,
            ardop_enabled: false,
            ardop_command_port: 8515,
            ardop_data_port: 8516,
            kiss_enabled: false,
            kiss_port: 8100,
            websocket_enabled: false,
            websocket_port: 8400,
            websocket_token: None,
            websocket_allowed_origins: Vec::new(),
            websocket_allow_address_origin: false,
            mdns_enabled: false,
            sessionless_tx_enabled: false,
            listen_on_start: false,
        }
    }
}

impl Default for EngineSection {
    fn default() -> Self {
        Self {
            profile: "HF_STANDARD".to_string(),
            callsign: String::new(),
            grid: None,
            arq_enabled: false,
            rate_loop_probe_interval: 0,
            rate_loop_probe_offset: 0,
            cp_gate_enabled: false,
            cp_negotiation_enabled: false,
        }
    }
}

impl Default for StationIdConfig {
    fn default() -> Self {
        Self {
            busy_hold_ms: 0,
            id_interval_secs: 540,
            beacon_interval_secs: 0,
            cwid: CwIdPolicy::Host,
            cwid_wpm: MAX_CWID_WPM,
        }
    }
}

/// The environment config discovery reads (COP-49). Injected rather than
/// read inside [`config_candidates`] so every platform's search order is
/// testable on any host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigEnv {
    /// Use the Windows search order.
    pub windows: bool,
    /// `HOME`.
    pub home: Option<OsString>,
    /// `XDG_CONFIG_HOME`.
    pub xdg_config_home: Option<OsString>,
    /// `APPDATA` (Windows only).
    pub appdata: Option<OsString>,
}

impl ConfigEnv {
    /// This process's environment and platform.
    pub fn from_process() -> Self {
        Self {
            windows: cfg!(windows),
            home: std::env::var_os("HOME"),
            xdg_config_home: std::env::var_os("XDG_CONFIG_HOME"),
            appdata: std::env::var_os("APPDATA"),
        }
    }
}

/// COP-49: the config files `coppad` tries, in order, when no path is given:
///
/// 1. `coppad.toml` in the working directory (relative, as printed);
/// 2. Unix: `$XDG_CONFIG_HOME/coppa/coppad.toml` if that variable is
///    absolute, else `$HOME/.config/coppa/coppad.toml` if `HOME` is;
///    Windows: `%APPDATA%\coppa\coppad.toml`;
/// 3. Unix only: [`SYSTEM_CONFIG_PATH`].
///
/// Empty variables are ignored, and so are relative `XDG_CONFIG_HOME` and
/// `HOME` values (the XDG spec says to ignore relative paths). `APPDATA` is
/// set by the OS and only needs to be non-empty.
pub fn config_candidates(env: &ConfigEnv) -> Vec<PathBuf> {
    config_candidates_named(env, CONFIG_FILE_NAME)
}

/// COP-85: [`config_candidates`] for a file named `file_name` (for an
/// instance, `coppad-NAME.toml`), in the same directories and order.
pub fn config_candidates_named(env: &ConfigEnv, file_name: &str) -> Vec<PathBuf> {
    let mut candidates = vec![PathBuf::from(file_name)];
    if env.windows {
        if let Some(appdata) = non_empty(&env.appdata) {
            candidates.push(Path::new(appdata).join("coppa").join(file_name));
        }
    } else {
        let user_dir = rooted(&env.xdg_config_home)
            .map(PathBuf::from)
            .or_else(|| rooted(&env.home).map(|home| Path::new(home).join(".config")));
        if let Some(dir) = user_dir {
            candidates.push(dir.join("coppa").join(file_name));
        }
        candidates.push(
            Path::new(SYSTEM_CONFIG_PATH)
                .parent()
                .unwrap_or(Path::new("/"))
                .join(file_name),
        );
    }
    candidates
}

/// COP-85: the config file name an instance searches for: `coppad.toml`
/// without an instance, `coppad-NAME.toml` with one.
pub fn config_file_name(instance: Option<&str>) -> String {
    match instance {
        Some(name) => format!("coppad-{name}.toml"),
        None => CONFIG_FILE_NAME.to_string(),
    }
}

/// The longest `--instance` name.
pub const MAX_INSTANCE_NAME_CHARS: usize = 32;

/// COP-85: an instance name is 1 to 32 ASCII letters, digits and hyphens,
/// not starting or ending with a hyphen, so it is safe in a file name, a log
/// prefix, a systemd `%i` and an mDNS host label.
pub fn check_instance_name(name: &str) -> Result<(), String> {
    let valid = (1..=MAX_INSTANCE_NAME_CHARS).contains(&name.len())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if valid {
        Ok(())
    } else {
        Err(format!(
            "use 1 to {MAX_INSTANCE_NAME_CHARS} letters, digits and hyphens, not starting or \
             ending with a hyphen"
        ))
    }
}

fn non_empty(value: &Option<OsString>) -> Option<&OsStr> {
    value.as_deref().filter(|value| !value.is_empty())
}

/// A non-empty value that is an absolute Unix path. `has_root` rather than
/// `is_absolute` so the Unix order is also testable on a Windows host, where
/// `/home/op` has no drive prefix; on Unix the two are the same.
fn rooted(value: &Option<OsString>) -> Option<&OsStr> {
    non_empty(value).filter(|value| Path::new(value).has_root())
}

/// The error for a discovered file that exists but cannot be used. The same
/// wording the implicit `./coppad.toml` has always used.
fn parse_error(path: &Path, e: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("Failed to parse config {}: {}", path.display(), e)
}

/// Keys shared with the CLI, preserving whether a key was written in TOML.
/// Typed daemon defaults cannot distinguish an omitted key from an explicit one.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SharedSettings {
    pub callsign: Option<String>,
    pub profile: Option<String>,
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    pub ptt_method: Option<String>,
    pub rigctld_address: Option<String>,
    pub ptt_pre_delay_ms: Option<u64>,
    pub ptt_tail_delay_ms: Option<u64>,
    /// COP-333: station key-down limit read by `coppa tx` and `coppa tune`.
    pub max_tx_duration_s: Option<u64>,
    pub frequency_hz: Option<u64>,
    pub band: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SharedToml {
    engine: SharedEngine,
    audio: SharedAudio,
    radio: SharedRadio,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct SharedEngine {
    callsign: Option<String>,
    profile: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct SharedAudio {
    input_device: Option<String>,
    output_device: Option<String>,
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct SharedRadio {
    ptt_method: Option<String>,
    rigctld_address: Option<String>,
    ptt_pre_delay_ms: Option<u64>,
    ptt_tail_delay_ms: Option<u64>,
    max_tx_duration_s: Option<u64>,
    frequency_hz: Option<u64>,
    band: Option<String>,
}
impl SharedSettings {
    fn from_validated_toml(text: &str) -> anyhow::Result<Self> {
        let view: SharedToml = toml::from_str(text)?;
        let nonempty = |v: Option<String>| v.filter(|s| !s.is_empty());
        Ok(Self {
            callsign: nonempty(view.engine.callsign),
            profile: view.engine.profile,
            input_device: nonempty(view.audio.input_device),
            output_device: nonempty(view.audio.output_device),
            ptt_method: view.radio.ptt_method,
            rigctld_address: view.radio.rigctld_address,
            ptt_pre_delay_ms: view.radio.ptt_pre_delay_ms,
            ptt_tail_delay_ms: view.radio.ptt_tail_delay_ms,
            max_tx_duration_s: view.radio.max_tx_duration_s,
            frequency_hz: view.radio.frequency_hz,
            band: view.radio.band,
        })
    }
}

/// The result of [`DaemonConfig::discover`].
#[derive(Debug, Clone)]
pub struct Discovered {
    /// The loaded file's configuration, or the defaults if none was found.
    pub config: DaemonConfig,
    /// Explicitly written CLI-shared keys from the same file.
    #[allow(dead_code)]
    // coppad compiles this module too; the CLI consumes this field through the library.
    pub shared: SharedSettings,
    /// The file that was loaded, if any.
    pub source: Option<PathBuf>,
    /// Every candidate examined, in order, up to and including `source`.
    pub searched: Vec<PathBuf>,
    /// Candidates skipped because a parent directory could not be entered.
    pub permission_denied: Vec<PathBuf>,
}

impl Discovered {
    /// `searched` as a comma-separated list, marking each candidate in
    /// `permission_denied` with `(permission denied)`.
    pub fn search_summary(&self) -> String {
        self.searched
            .iter()
            .map(|path| {
                if self.permission_denied.contains(path) {
                    format!("{} (permission denied)", path.display())
                } else {
                    path.display().to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

/// COP-85: keys a SIGHUP reload applies to the running daemon, as
/// (section, key). Every other key keeps its running value until a restart,
/// so a key added later is restart-only until it is listed here.
/// `cp_gate_enabled` and `cp_negotiation_enabled` stay out: turning
/// negotiation off mid-handshake could leave two stations on different CP
/// profiles.
pub const RELOADABLE_KEYS: &[(&str, &str)] = &[
    ("radio", "ptt_pre_delay_ms"),
    ("radio", "ptt_tail_delay_ms"),
    ("radio", "max_tx_duration_s"),
    ("radio", "turnaround_ms"),
    ("radio", "host_rig_control"),
    ("station_id", "busy_hold_ms"),
    ("station_id", "id_interval_secs"),
    ("station_id", "beacon_interval_secs"),
    ("station_id", "cwid"),
    ("station_id", "cwid_wpm"),
    ("engine", "callsign"),
    ("engine", "grid"),
    ("session", "max_codewords_per_frame"),
    ("host", "sessionless_tx_enabled"),
];

/// COP-85: what a reload changes. Labels are `[section] key` and never carry
/// a value, so a changed `websocket_token` is never logged.
#[derive(Debug, Clone)]
pub struct ReloadPlan {
    /// The running configuration with every changed reloadable key taken
    /// from the file.
    pub effective: DaemonConfig,
    /// Reloadable keys whose value changed, in section and key order.
    pub applied: Vec<String>,
    /// Restart-only keys whose value changed; they keep their running value.
    pub restart_required: Vec<String>,
}

impl ReloadPlan {
    /// Whether the reload applied `[section] key`.
    pub fn applies(&self, section: &str, key: &str) -> bool {
        let label = reload_label(section, key);
        self.applied.contains(&label)
    }
}

fn reload_label(section: &str, key: &str) -> String {
    format!("[{section}] {key}")
}

/// COP-85: compare the running configuration with a freshly loaded `file`
/// key by key. A changed key in [`RELOADABLE_KEYS`] is copied into the
/// result; any other changed key is reported as restart-only and keeps its
/// running value.
pub fn plan_reload(running: &DaemonConfig, file: &DaemonConfig) -> anyhow::Result<ReloadPlan> {
    use std::collections::BTreeSet;
    use toml::{Table, Value};

    fn as_table(config: &DaemonConfig) -> anyhow::Result<Table> {
        match Value::try_from(config)? {
            Value::Table(table) => Ok(table),
            other => anyhow::bail!("configuration serialized as {}", other.type_str()),
        }
    }

    let mut effective = as_table(running)?;
    let file = as_table(file)?;
    let mut applied = Vec::new();
    let mut restart_required = Vec::new();
    let sections: BTreeSet<String> = effective.keys().chain(file.keys()).cloned().collect();
    for section in sections {
        let old = effective.get(&section).cloned();
        let new = file.get(&section).cloned();
        if old == new {
            continue;
        }
        let (old_keys, new_keys) = match (old, new) {
            (Some(Value::Table(old)), Some(Value::Table(new))) => (old, new),
            (Some(Value::Table(old)), None) => (old, Table::new()),
            (None, Some(Value::Table(new))) => (Table::new(), new),
            // Not a section table: compared whole, and restart-only.
            _ => {
                restart_required.push(format!("[{section}]"));
                continue;
            }
        };
        let keys: BTreeSet<&String> = old_keys.keys().chain(new_keys.keys()).collect();
        for key in keys {
            let new_value = new_keys.get(key);
            if old_keys.get(key) == new_value {
                continue;
            }
            let label = reload_label(&section, key);
            if !RELOADABLE_KEYS.contains(&(section.as_str(), key.as_str())) {
                restart_required.push(label);
                continue;
            }
            let table = effective
                .entry(section.clone())
                .or_insert_with(|| Value::Table(Table::new()));
            if let Value::Table(table) = table {
                match new_value {
                    Some(value) => {
                        table.insert(key.clone(), value.clone());
                    }
                    None => {
                        table.remove(key);
                    }
                }
            }
            applied.push(label);
        }
    }
    let effective: DaemonConfig = Value::Table(effective).try_into()?;
    Ok(ReloadPlan {
        effective,
        applied,
        restart_required,
    })
}

impl DaemonConfig {
    /// Load configuration from a TOML file.
    pub fn load<P: AsRef<Path>>(path: P) -> anyhow::Result<Self> {
        Ok(Self::load_with_shared(path)?.0)
    }

    /// Load the strict daemon config and the presence-aware CLI view in one read.
    pub fn load_with_shared<P: AsRef<Path>>(path: P) -> anyhow::Result<(Self, SharedSettings)> {
        let contents = std::fs::read_to_string(path.as_ref())?;
        let config: Self = toml::from_str(&contents)?;
        let shared = SharedSettings::from_validated_toml(&contents)?;
        Ok((config, shared))
    }

    /// COP-49: load the first of `candidates` that exists, or the built-in
    /// defaults when none does. Files are never merged.
    ///
    /// A candidate is skipped when `fs::metadata` reports it absent
    /// (`NotFound`, `NotADirectory`) or unreachable (`PermissionDenied`, e.g.
    /// a home directory hidden by systemd's `ProtectHome=yes`; recorded in
    /// [`Discovered::permission_denied`]). `Path::exists` cannot make that
    /// distinction: it reports an unreachable file as absent. Any other
    /// error, or a visible file that cannot be read or parsed (a directory,
    /// an unreadable file, bad TOML, an unknown key), is fatal and names the
    /// path.
    pub fn discover(candidates: &[PathBuf]) -> anyhow::Result<Discovered> {
        let mut searched = Vec::new();
        let mut permission_denied = Vec::new();
        for path in candidates {
            searched.push(path.clone());
            match std::fs::metadata(path) {
                Ok(_) => {}
                Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                    continue;
                }
                Err(e) if e.kind() == ErrorKind::PermissionDenied => {
                    permission_denied.push(path.clone());
                    continue;
                }
                Err(e) => return Err(parse_error(path, e)),
            }
            let (config, shared) =
                Self::load_with_shared(path).map_err(|e| parse_error(path, e))?;
            return Ok(Discovered {
                config,
                shared,
                source: Some(path.clone()),
                searched,
                permission_denied,
            });
        }
        Ok(Discovered {
            config: Self::default(),
            shared: SharedSettings::default(),
            source: None,
            searched,
            permission_denied,
        })
    }

    /// COP-85: every config gate run mode applies before it touches hardware
    /// or binds a socket, in the order startup reports them. The profile
    /// check comes first so a typo'd name is reported as an unknown profile,
    /// not through `check_sample_rate`'s fallback rate. The build checks read
    /// this binary's own features. `--check` does not call it.
    pub fn check_for_run(&self) -> Result<(), String> {
        self.check_tci(cfg!(feature = "tci"))?;
        self.check_profile()?;
        self.check_buffer_size()?;
        self.check_sample_rate()?;
        self.check_audio_selectors()?;
        self.check_session()?;
        self.check_station_id()?;
        self.check_recording()?;
        self.check_radio_timing()?;
        self.check_profile_airtime()?;
        self.check_websocket_auth()?;
        self.check_websocket_built(cfg!(feature = "websocket"))?;
        self.check_ardop_built(cfg!(feature = "ardop"))?;
        self.check_kiss_built(cfg!(feature = "kiss-tnc"))?;
        self.check_mdns(cfg!(feature = "mdns"))?;
        if self.audio.backend == AudioBackend::Tci {
            Ok(())
        } else {
            self.check_devices_built(cfg!(feature = "cpal-backend"))
        }
    }

    /// Whether either audio or PTT requires one shared TCI connection.
    pub fn uses_tci(&self) -> bool {
        self.audio.backend == AudioBackend::Tci
            || matches!(self.radio.ptt_config(), Ok(PttConfig::Tci))
    }

    /// COP-282: the TCI gates, in order: the feature, the address, the
    /// address form, TCI audio needing TCI PTT, and no sound-card selector
    /// beside TCI audio. `built` is whether this binary has the `tci` feature.
    pub fn check_tci(&self, built: bool) -> Result<(), String> {
        let audio = self.audio.backend == AudioBackend::Tci;
        let ptt = matches!(self.radio.ptt_config(), Ok(PttConfig::Tci));
        if audio && !built {
            return Err("[audio] backend = \"tci\" is set, but this coppad was built without the tci feature; rebuild with --features tci, or set backend = \"cpal\"".into());
        }
        if ptt && !built {
            return Err("[radio] ptt_method = \"tci\" is set, but this coppad was built without the tci feature; rebuild with --features tci, or choose another ptt_method".into());
        }
        if audio || ptt {
            if self
                .radio
                .tci_address
                .as_deref()
                .is_none_or(|a| a.trim().is_empty())
            {
                return Err("[radio] tci_address must be set when [audio] backend or [radio] ptt_method is \"tci\": the address of the SDR program's TCI server, for example \"127.0.0.1:40001\"".into());
            }
            self.radio.tci_url()?;
        }
        if audio {
            if !ptt {
                return Err("[audio] backend = \"tci\" needs [radio] ptt_method = \"tci\": the radio transmits TCI audio only when coppad keys it over TCI".into());
            }
            for (key, value) in [
                ("input_device", &self.audio.input_device),
                ("output_device", &self.audio.output_device),
                ("input_device_id", &self.audio.input_device_id),
                ("output_device_id", &self.audio.output_device_id),
            ] {
                if !value.is_empty() {
                    return Err(format!(
                        "[audio] {key} = {value:?} is a sound-card setting, but [audio] backend = \"tci\"; clear it or set backend = \"cpal\""
                    ));
                }
            }
        }
        Ok(())
    }

    /// COP-85: the gates a SIGHUP reload applies before it changes anything:
    /// [`Self::check_for_run`], then the `[radio] ptt_method` and frequency
    /// parses `EventLoop::new` would otherwise reject. Hardware (port binds,
    /// device opens, rigctld) is not checked.
    pub fn check_for_reload(&self) -> Result<(), String> {
        self.check_for_run()?;
        self.radio
            .ptt_config()
            .map_err(|e| format!("invalid [radio] ptt_method: {e}"))?;
        self.radio.frequency_config()?;
        Ok(())
    }

    /// COP-32: a build without `cpal-backend` opens no audio device, so a
    /// named one can never be found. `cpal_built` is whether this binary has
    /// the feature.
    pub fn check_devices_built(&self, cpal_built: bool) -> Result<(), String> {
        if cpal_built {
            return Ok(());
        }
        for (key, name) in [
            ("input_device", &self.audio.input_device),
            ("output_device", &self.audio.output_device),
            ("input_device_id", &self.audio.input_device_id),
            ("output_device_id", &self.audio.output_device_id),
        ] {
            if !name.is_empty() {
                return Err(format!(
                    "[audio] {key} = {name:?} is set, but this coppad was built without the \
                     cpal-backend feature and opens no audio devices; rebuild with \
                     --features cpal-backend, or clear [audio] {key}"
                ));
            }
        }
        Ok(())
    }

    /// COP-36: `[engine] profile` must name a built-in profile
    /// (case-insensitive). `EventLoop::new` would otherwise build a
    /// level-derived engine from the typo with no warning. Checked by run mode
    /// before any hardware is touched; `--check` does not call it.
    pub fn check_profile(&self) -> Result<(), String> {
        if coppa_engine::profiles::get_profile(&self.engine.profile).is_some() {
            return Ok(());
        }
        Err(format!(
            "[engine] profile = \"{}\" is not a known profile; use one of: {}",
            self.engine.profile,
            coppa_engine::profiles::list_profiles().join(", ")
        ))
    }

    /// COP-69: validate the `[session]` section (the codeword cap), naming
    /// the key on failure. Called by run mode before any hardware or socket
    /// is touched, like every other config check.
    pub fn check_session(&self) -> Result<(), String> {
        self.session.check()
    }

    /// COP-84: validate `[station_id] cwid_wpm` (10-20), naming the key and
    /// the rule on failure. Called by run mode before any hardware or socket
    /// is touched; `--check` does not call it.
    pub fn check_station_id(&self) -> Result<(), String> {
        let wpm = self.station_id.cwid_wpm;
        if (MIN_CWID_WPM..=MAX_CWID_WPM).contains(&wpm) {
            return Ok(());
        }
        Err(format!(
            "[station_id] cwid_wpm = {wpm} is outside {MIN_CWID_WPM}-{MAX_CWID_WPM}; \
             47 CFR 97.119(b)(1) caps an automatic CW ID at 20 WPM"
        ))
    }

    /// COP-278: validate the `[recording]` section, naming the key on
    /// failure. The ranges are checked whether or not recording is enabled;
    /// the directory only when it is. Called by run mode before any hardware
    /// or socket is touched; `--check` does not call it. Whether the
    /// directory is usable is checked later, by `Recorder::start`.
    pub fn check_recording(&self) -> Result<(), String> {
        let recording = &self.recording;
        if recording.enabled && !Path::new(&recording.directory).is_absolute() {
            return Err(
                "[recording] enabled = true needs [recording] directory set to an absolute path"
                    .to_string(),
            );
        }
        if recording.max_total_mb == 0 {
            return Err(
                "[recording] max_total_mb = 0 is not supported; set at least 1".to_string(),
            );
        }
        let minutes = recording.max_file_minutes;
        if !(1..=MAX_RECORDING_FILE_MINUTES).contains(&minutes) {
            return Err(format!(
                "[recording] max_file_minutes = {minutes} is outside 1-{MAX_RECORDING_FILE_MINUTES}"
            ));
        }
        Ok(())
    }

    /// COP-321: validate the `[radio]` PTT timing, naming the keys and the
    /// rule on failure. `max_tx_duration_s` must be 1-3600, and
    /// `ptt_pre_delay_ms + ptt_tail_delay_ms` must be less than
    /// `max_tx_duration_s` x 1000. Without this, a zero limit cancels every
    /// transmission the moment PTT is keyed; delays that fill the limit key a
    /// silent carrier while the event loop is held in the pre-delay wait and
    /// cannot run the PTT backstop; and an absurd `max_tx_duration_s`
    /// overflows the event loop's keyed-interval deadline arithmetic while
    /// PTT is keyed. Called by run mode before any hardware or socket is
    /// touched, and by every SIGHUP reload through [`Self::check_for_run`];
    /// `--check` does not call it.
    pub fn check_radio_timing(&self) -> Result<(), String> {
        let radio = &self.radio;
        let max = radio.max_tx_duration_s;
        let pre = radio.ptt_pre_delay_ms;
        let tail = radio.ptt_tail_delay_ms;
        match check_ptt_timing(max, pre, tail) {
            Err(PttTimingError::LimitOutOfRange) => Err(format!(
                "[radio] max_tx_duration_s = {max} is outside \
                 {MIN_MAX_TX_DURATION_S}-{MAX_MAX_TX_DURATION_S}"
            )),
            Err(PttTimingError::DelaysFillLimit {
                delays_ms,
                limit_ms,
            }) => Err(format!(
                "[radio] ptt_pre_delay_ms ({pre}) + ptt_tail_delay_ms ({tail}) = {delays_ms} ms \
                 must be less than [radio] max_tx_duration_s ({max} s = {limit_ms} ms)"
            )),
            Ok(()) => Ok(()),
        }
    }

    /// Refuse a profile whose shortest station-ID frame outlasts the TX watchdog.
    pub fn check_profile_airtime(&self) -> Result<(), String> {
        let profile = coppa_engine::profiles::get_profile(&self.engine.profile)
            .ok_or_else(|| "unknown engine profile".to_string())?;
        let frame_s = coppa_engine::ladder::profile_level(profile, 1)
            .expect("every named profile carries level 1")
            .airtime_s;
        let radio = &self.radio;
        let pre = radio.ptt_pre_delay_ms as f64 / 1000.0;
        let tail = radio.ptt_tail_delay_ms as f64 / 1000.0;
        let keyed = pre + frame_s + tail;
        if keyed > radio.max_tx_duration_s as f64 {
            return Err(format!(
                "[engine] profile = \"{}\": its shortest speed level 1 frame keys the transmitter for {:.2} s ({:.2} s PTT pre-delay, {:.2} s frame, {:.2} s PTT tail), more than [radio] max_tx_duration_s = {}. Station ID goes at level 1, so raise max_tx_duration_s to at least {} or shorten the PTT delays",
                profile.name, keyed, pre, frame_s, tail, radio.max_tx_duration_s, keyed.ceil() as u32
            ));
        }
        Ok(())
    }

    /// COP-36: `[audio] buffer_size` sizes the RX and TX audio rings, and a
    /// zero-capacity ring silently drops every sample. Checked by run mode
    /// before any hardware is touched; `--check` does not call it.
    pub fn check_buffer_size(&self) -> Result<(), String> {
        if self.audio.buffer_size > 0 {
            return Ok(());
        }
        Err(format!(
            "[audio] buffer_size = 0 is not supported: a zero-sample ring buffer drops \
             all audio; set buffer_size = {}",
            AudioConfig::default().buffer_size
        ))
    }

    /// COP-50: `[host] websocket_enabled = true` needs a build with the
    /// `websocket` feature (`built`); without it no listener would start and
    /// nothing would say so. Checked by run mode before any hardware is touched.
    pub fn check_websocket_built(&self, built: bool) -> Result<(), String> {
        if built || !self.host.websocket_enabled {
            return Ok(());
        }

        Err(
            "[host] websocket_enabled = true is set, but this coppad was built without the \
             websocket feature and starts no WebSocket server; rebuild with --features \
             websocket, or set websocket_enabled = false"
                .to_string(),
        )
    }

    /// COP-97: an ARDOP-enabled config needs a build with the `ardop`
    /// feature, checked in every build (the keys deserialize in every
    /// build).
    pub fn check_ardop_built(&self, built: bool) -> Result<(), String> {
        if built || !self.host.ardop_enabled {
            return Ok(());
        }

        Err(
            "[host] ardop_enabled = true is set, but this coppad was built without the \
             ardop feature and starts no ARDOP host interface; rebuild with --features \
             ardop, or set ardop_enabled = false"
                .to_string(),
        )
    }

    /// An enabled KISS interface requires the kiss-tnc build feature.
    pub fn check_kiss_built(&self, built: bool) -> Result<(), String> {
        if built || !self.host.kiss_enabled {
            return Ok(());
        }
        Err("[host] kiss_enabled = true is set, but this coppad was built without the kiss-tnc feature and starts no KISS datagram interface; rebuild with --features kiss-tnc, or set kiss_enabled = false".into())
    }

    /// COP-140: `[host] mdns_enabled = true` needs a build with the `mdns`
    /// feature (`built`), the WebSocket listener it advertises, and a
    /// WebSocket bind address other hosts can reach (COP-303:
    /// `websocket_bind_address` when set, else `bind_address`). A host name
    /// such as `localhost` passes here; run mode checks the address it binds
    /// to as well. Checked by run mode before any hardware is touched;
    /// `--check` does not call it.
    pub fn check_mdns(&self, built: bool) -> Result<(), String> {
        let host = &self.host;
        if !host.mdns_enabled {
            return Ok(());
        }
        if !built {
            return Err(
                "[host] mdns_enabled = true is set, but this coppad was built without the \
                 mdns feature and advertises nothing; rebuild with --features mdns, or set \
                 mdns_enabled = false"
                    .to_string(),
            );
        }
        if !host.websocket_enabled {
            return Err(
                "[host] mdns_enabled = true needs [host] websocket_enabled = true: coppad \
                 advertises its WebSocket port (the operator page and /health) and nothing else"
                    .to_string(),
            );
        }
        let (key, address) = host.websocket_bind_setting();
        let literal = address.trim_start_matches('[').trim_end_matches(']');
        if let Ok(ip) = literal.parse::<std::net::IpAddr>() {
            let bound = std::net::SocketAddr::new(ip, host.websocket_port);
            if crate::mdns::advertisement(bound).is_err() {
                return Err(crate::mdns::unreachable_bind_address(key, address));
            }
        }
        Ok(())
    }

    /// A positive preferred hardware rate is required before opening audio.
    /// The live backend picks a supported rate and converts to the engine rate.
    pub fn check_sample_rate(&self) -> Result<(), String> {
        if self.audio.sample_rate > 0 {
            return Ok(());
        }
        Err(
            "[audio] sample_rate = 0 is not supported: set a positive preferred hardware rate"
                .into(),
        )
    }

    /// A name and ID for the same direction would make selection ambiguous.
    pub fn check_audio_selectors(&self) -> Result<(), String> {
        for (direction, name, id) in [
            (
                "input",
                &self.audio.input_device,
                &self.audio.input_device_id,
            ),
            (
                "output",
                &self.audio.output_device,
                &self.audio.output_device_id,
            ),
        ] {
            if !name.is_empty() && !id.is_empty() {
                return Err(format!(
                    "[audio] {direction}_device and {direction}_device_id cannot both be set"
                ));
            }
        }
        Ok(())
    }

    /// COP-53: a WebSocket-enabled daemon needs a usable `[host]
    /// websocket_token` and a well-formed `[host] websocket_allowed_origins`,
    /// whatever `bind_address` is: a web page in the operator's own browser
    /// reaches a loopback port too. Checked by run mode before any socket is
    /// bound; `--check` does not call it.
    pub fn check_websocket_auth(&self) -> Result<(), String> {
        if !self.host.websocket_enabled {
            return Ok(());
        }
        let Some(token) = &self.host.websocket_token else {
            return Err(format!(
                "[host] websocket_enabled = true requires [host] websocket_token: set it to \
                 a random value of at least {MIN_WEBSOCKET_TOKEN_CHARS} characters, for \
                 example the output of `openssl rand -hex 32`"
            ));
        };
        let token = token.expose();
        let length = token.chars().count();
        if length < MIN_WEBSOCKET_TOKEN_CHARS {
            return Err(format!(
                "[host] websocket_token is {length} characters long; it must be at least \
                 {MIN_WEBSOCKET_TOKEN_CHARS}, for example the output of `openssl rand -hex 32`"
            ));
        }
        if !token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~'))
        {
            return Err(
                "[host] websocket_token may contain only letters, digits, '-', '.', \
                 '_' and '~'"
                    .to_string(),
            );
        }
        if is_published_example_token(token) {
            return Err(
                "[host] websocket_token is an example value published in coppa's documentation, \
                 so anyone can read it; generate a new one with `openssl rand -hex 32`"
                    .to_string(),
            );
        }
        for entry in &self.host.websocket_allowed_origins {
            check_origin_entry(entry).map_err(|reason| {
                format!("[host] websocket_allowed_origins entry {entry:?} {reason}")
            })?;
        }
        Ok(())
    }
}

/// COP-53: the shortest `[host] websocket_token` run mode accepts.
const MIN_WEBSOCKET_TOKEN_CHARS: usize = 16;

/// COP-329: SHA-256 of the WebSocket token printed by docs/OPERATING.md in 638ee1a.
const PUBLISHED_EXAMPLE_TOKEN_SHA256: [[u8; 32]; 1] = [[
    0xeb, 0x65, 0xdc, 0x6a, 0x7a, 0x33, 0x9b, 0xf0, 0x5a, 0x0b, 0x75, 0x70, 0x59, 0xf1, 0x77, 0xb4,
    0x08, 0x46, 0x24, 0x46, 0x94, 0x75, 0x7c, 0xae, 0xab, 0x4d, 0x63, 0xfc, 0xfd, 0xce, 0xfd, 0xeb,
]];

fn is_published_example_token(token: &str) -> bool {
    let digest = sha2::Sha256::digest(token.as_bytes());
    PUBLISHED_EXAMPLE_TOKEN_SHA256
        .iter()
        .any(|published| digest.as_slice() == published)
}

/// COP-53: why `entry` is not a browser origin (`scheme "://" host [":"
/// port]`), or `Ok`. The caller prefixes the key and the entry. The first
/// matching rule decides the message.
fn check_origin_entry(entry: &str) -> Result<(), String> {
    const SHAPE: &str =
        "is not an origin: write scheme://host[:port], for example \"http://localhost:3000\"";
    if entry.contains('*') {
        return Err(
            "is not an origin: wildcards are not supported; list each scheme://host[:port]"
                .to_string(),
        );
    }
    if entry.eq_ignore_ascii_case("null") {
        return Err(
            "is never allowed: it is the origin of sandboxed frames and file:// pages".to_string(),
        );
    }
    let Some((scheme, rest)) = entry.split_once("://") else {
        return Err(SHAPE.to_string());
    };
    if rest.is_empty() {
        return Err(SHAPE.to_string());
    }
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err("is not an origin: only http and https origins are supported".to_string());
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if let Some((_, host_port)) = authority.rsplit_once('@') {
        return Err(format!(
            "is not an origin: an origin has no user name; write \"{scheme}://{host_port}\""
        ));
    }
    if !tail.is_empty() {
        return Err(format!(
            "is not an origin: an origin has no path, query or fragment; write \
             \"{scheme}://{authority}\""
        ));
    }
    let (host, port) = split_host_port(authority)?;
    let Some(port) = port else {
        return Ok(());
    };
    let port: u16 = match port.parse() {
        Ok(p) if p > 0 && port.bytes().all(|b| b.is_ascii_digit()) => p,
        _ => return Err("is not an origin: it has an invalid port".to_string()),
    };
    let default_port = if scheme == "http" { 80 } else { 443 };
    if port == default_port {
        return Err(format!(
            "names the default port, which browsers omit: write \"{scheme}://{host}\""
        ));
    }
    Ok(())
}

/// Split an origin's authority into a validated host and an optional raw
/// port string, for [`check_origin_entry`].
fn split_host_port(authority: &str) -> Result<(&str, Option<&str>), String> {
    const HOST: &str = "is not an origin: its host may contain only letters, digits, '-' and \
                        '.' (write internationalized names in their xn-- form)";
    if authority.starts_with('[') {
        let Some(close) = authority.find(']') else {
            return Err(HOST.to_string());
        };
        let (host, after) = authority.split_at(close + 1);
        let inner = &host[1..host.len() - 1];
        if inner.is_empty()
            || !inner
                .chars()
                .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.')
        {
            return Err(HOST.to_string());
        }
        return match after {
            "" => Ok((host, None)),
            _ => match after.strip_prefix(':') {
                Some(port) => Ok((host, Some(port))),
                None => Err(HOST.to_string()),
            },
        };
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if host.is_empty()
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return Err(HOST.to_string());
    }
    Ok((host, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_config() {
        let config = DaemonConfig::default();
        assert_eq!(config.audio.sample_rate, 48_000);
        assert_eq!(config.audio.input_channel, 0);
        assert_eq!(config.audio.output_channel, 0);
        assert!(config.audio.input_device_id.is_empty());
        assert!(config.audio.output_device_id.is_empty());
        assert_eq!(config.host.vara_command_port, 8300);
        assert!(!config.host.vara_enabled);
        assert!(!config.host.websocket_enabled);
        assert_eq!(config.radio.ptt_method, "none");
        assert_eq!(config.radio.ptt_tail_delay_ms, 200);
        assert_eq!(config.radio.max_tx_duration_s, 30);
    }

    #[test]
    fn test_default_config_serializes_and_roundtrips() {
        // `coppad --print-default-config` prints exactly this serialization.
        let printed = toml::to_string_pretty(&DaemonConfig::default()).unwrap();
        assert!(
            !printed.contains("grid"),
            "an unset grid is omitted: {printed}"
        );
        let mut grid_set = DaemonConfig::default();
        grid_set.engine.grid = Some("FN20".to_string());
        assert!(toml::to_string_pretty(&grid_set)
            .unwrap()
            .contains("grid = \"FN20\""));

        // COP-53: an unset token is omitted; the empty allowlist is printed.
        assert!(
            printed.contains("websocket_allowed_origins = []"),
            "{printed}"
        );
        assert!(!printed.contains("websocket_token"), "{printed}");

        let parsed: DaemonConfig = toml::from_str(&printed).unwrap();
        assert_eq!(toml::to_string_pretty(&parsed).unwrap(), printed);
        assert_eq!(parsed.audio.sample_rate, 48_000);
        assert_eq!(parsed.audio.input_channel, 0);
        assert_eq!(parsed.audio.output_channel, 0);
        assert_eq!(parsed.radio.ptt_method, "none");
        assert_eq!(parsed.engine.profile, "HF_STANDARD");
        assert_eq!(parsed.engine.grid, None);
        assert_eq!(parsed.station_id.id_interval_secs, 540);
    }

    #[test]
    fn test_parse_toml() {
        let toml = r#"
[audio]
sample_rate = 44100
buffer_size = 4096

[radio]
ptt_method = "rigctld"

[host]
vara_enabled = true
websocket_enabled = true

[engine]
profile = "HF_ROBUST"
callsign = "VK2ABC"
"#;
        let config: DaemonConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.audio.sample_rate, 44100);
        assert_eq!(config.radio.ptt_method, "rigctld");
        assert!(config.host.websocket_enabled);
        assert_eq!(config.engine.callsign, "VK2ABC");
    }

    #[test]
    fn test_rate_loop_probing_defaults_to_disabled() {
        let config = DaemonConfig::default();
        assert_eq!(
            config.engine.rate_loop_probe_interval, 0,
            "active overshoot probing must be off by default"
        );
        assert_eq!(config.engine.rate_loop_probe_offset, 0);
    }

    #[test]
    fn test_rate_loop_probing_toml_override() {
        let toml = r#"
[engine]
rate_loop_probe_interval = 2
rate_loop_probe_offset = 1
"#;
        let config: DaemonConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.engine.rate_loop_probe_interval, 2);
        assert_eq!(config.engine.rate_loop_probe_offset, 1);
    }

    #[test]
    fn test_sessionless_tx_defaults_to_disabled() {
        assert!(!DaemonConfig::default().host.sessionless_tx_enabled);
        let config: DaemonConfig = toml::from_str("[host]\nvara_enabled = true").unwrap();
        assert!(!config.host.sessionless_tx_enabled);
    }

    #[test]
    fn test_sessionless_tx_toml_override() {
        let config: DaemonConfig = toml::from_str("[host]\nsessionless_tx_enabled = true").unwrap();
        assert!(config.host.sessionless_tx_enabled);
    }

    #[test]
    fn test_cp_gate_defaults_to_disabled() {
        let config = DaemonConfig::default();
        assert!(
            !config.engine.cp_gate_enabled,
            "CpGate daemon wiring must be off by default"
        );
    }

    #[test]
    fn test_cp_gate_toml_override() {
        let toml = r#"
[engine]
cp_gate_enabled = true
"#;
        let config: DaemonConfig = toml::from_str(toml).unwrap();
        assert!(config.engine.cp_gate_enabled);
    }

    #[test]
    fn test_cp_negotiation_defaults_to_disabled() {
        let config = DaemonConfig::default();
        assert!(
            !config.engine.cp_negotiation_enabled,
            "CP negotiation must stay off by default -- the flag alone never initiates \
             (needs `cp_gate_enabled` to propose and `arq_enabled` to receive), so \
             flipping it would mislead operators without changing behavior. See COP-2."
        );
    }

    /// The tripwire that makes a future *partial* flip impossible to land
    /// silently: enabling CP negotiation for real is a **conjunction of three
    /// flags**, so a change that flips one of them and calls the feature
    /// "enabled" is wrong, and must break here rather than in the field.
    /// Asserted on a single `DaemonConfig::default()` deliberately -- three
    /// separate one-flag tests can all pass while the conjunction is broken.
    /// See `cp_negotiation_enabled`'s field doc for what each of the three
    /// gates, and `coppa-daemon/src/event_loop.rs`'s
    /// `cp_negotiation_enabled_alone_never_initiates_without_cp_gate` for the
    /// enforcing behavioral test.
    #[test]
    fn test_cp_negotiation_requires_two_more_flags_by_default() {
        let config = DaemonConfig::default();
        assert!(
            !config.engine.arq_enabled
                && !config.engine.cp_gate_enabled
                && !config.engine.cp_negotiation_enabled,
            "live CP negotiation is the CONJUNCTION arq_enabled && cp_gate_enabled && \
             cp_negotiation_enabled; all three must default off, and no partial flip \
             may land without revisiting COP-2's flip gate (arq_enabled={}, \
             cp_gate_enabled={}, cp_negotiation_enabled={})",
            config.engine.arq_enabled,
            config.engine.cp_gate_enabled,
            config.engine.cp_negotiation_enabled
        );
    }

    #[test]
    fn test_cp_negotiation_toml_override() {
        let toml = r#"
[engine]
cp_negotiation_enabled = true
"#;
        let config: DaemonConfig = toml::from_str(toml).unwrap();
        assert!(config.engine.cp_negotiation_enabled);
    }

    // ── StationIdConfig defaults (Phase 4 Task 3) ─────────────────────

    #[test]
    fn test_station_id_config_defaults() {
        let config = DaemonConfig::default();
        assert_eq!(
            config.station_id.busy_hold_ms, 0,
            "busy-channel gate must be off by default"
        );
        assert_eq!(
            config.station_id.id_interval_secs, 540,
            "station-ID interval should default to 9 minutes (FCC margin)"
        );
        assert_eq!(
            config.station_id.beacon_interval_secs, 0,
            "beacon mode must be off by default"
        );
        assert_eq!(
            config.engine.callsign, "",
            "callsign must be unset by default"
        );
        assert_eq!(config.engine.grid, None);
    }

    #[test]
    fn test_parse_station_id_toml() {
        let toml = r#"
[engine]
callsign = "VK2ABC"
grid = "QF22"

[station_id]
busy_hold_ms = 250
id_interval_secs = 300
beacon_interval_secs = 600
"#;
        let config: DaemonConfig = toml::from_str(toml).unwrap();
        assert_eq!(config.engine.grid.as_deref(), Some("QF22"));
        assert_eq!(config.station_id.busy_hold_ms, 250);
        assert_eq!(config.station_id.id_interval_secs, 300);
        assert_eq!(config.station_id.beacon_interval_secs, 600);
    }

    // ── PttConfig::parse ──────────────────────────────────────────────

    #[test]
    fn test_ptt_parse_none() {
        assert_eq!(PttConfig::parse("none").unwrap(), PttConfig::None);
        assert_eq!(PttConfig::parse("").unwrap(), PttConfig::None);
        assert_eq!(PttConfig::parse("  none  ").unwrap(), PttConfig::None);
    }

    #[test]
    fn test_ptt_parse_vox_and_rigctld_backward_compatible() {
        assert_eq!(PttConfig::parse("vox").unwrap(), PttConfig::Vox);
        assert_eq!(PttConfig::parse("rigctld").unwrap(), PttConfig::Rigctld);
    }

    #[test]
    fn test_ptt_parse_serial_dtr() {
        assert_eq!(
            PttConfig::parse("serial:/dev/ttyUSB0:dtr").unwrap(),
            PttConfig::Serial {
                port: "/dev/ttyUSB0".to_string(),
                line: PttSerialLine::Dtr,
            }
        );
    }

    #[test]
    fn test_ptt_parse_serial_rts_case_insensitive() {
        assert_eq!(
            PttConfig::parse("serial:/dev/ttyUSB0:RTS").unwrap(),
            PttConfig::Serial {
                port: "/dev/ttyUSB0".to_string(),
                line: PttSerialLine::Rts,
            }
        );
    }

    #[test]
    fn test_ptt_parse_serial_missing_line_errors() {
        let err = PttConfig::parse("serial:/dev/ttyUSB0").unwrap_err();
        assert!(err.to_string().contains("serial:<port>:<dtr|rts>"));
    }

    #[test]
    fn test_ptt_parse_serial_unknown_line_errors() {
        let err = PttConfig::parse("serial:/dev/ttyUSB0:bogus").unwrap_err();
        assert!(err.to_string().contains("bogus"));
    }

    #[test]
    fn gpio_chardev_form_parses_chip_and_line() {
        for chip in ["pinctrl-bcm2711", "gpiochip0", "/dev/gpiochip0"] {
            assert_eq!(
                PttConfig::parse(&format!("gpio:{chip}:17")).unwrap(),
                PttConfig::Gpio {
                    line: GpioLine::Chardev {
                        chip: chip.to_string(),
                        line: 17
                    }
                },
                "{chip}"
            );
        }
    }

    #[test]
    fn gpio_number_form_is_the_legacy_sysfs_number() {
        assert_eq!(
            PttConfig::parse("gpio:529").unwrap(),
            PttConfig::Gpio {
                line: GpioLine::Sysfs(529)
            }
        );
    }

    #[test]
    fn gpio_parse_errors_name_the_expected_forms() {
        for bad in [
            "gpio:",
            "gpio::17",
            "gpio:chip:",
            "gpio:chip:x",
            "gpio:abc",
            "gpio:pinctrl-bcm2711:-1",
        ] {
            let err = PttConfig::parse(bad).unwrap_err().to_string();
            assert!(err.contains("\"gpio:<chip>:<line>\""), "{bad}: {err}");
            assert!(err.contains(&format!("{bad:?}")), "{bad}: {err}");
        }
        let err = PttConfig::parse("gpio:pinctrl-bcm2711:x")
            .unwrap_err()
            .to_string();
        assert_eq!(
            err,
            "gpio PTT config \"gpio:pinctrl-bcm2711:x\" has a line that is not a number; \
             expected \"gpio:<chip>:<line>\", for example \"gpio:pinctrl-bcm2711:17\""
        );
        // A bare "gpio" is an unknown method, and that error lists the form.
        let err = PttConfig::parse("gpio").unwrap_err().to_string();
        assert!(err.contains("\"gpio:<chip>:<line>\""), "{err}");
    }

    #[test]
    fn gpio_line_display_marks_the_sysfs_form() {
        assert_eq!(GpioLine::Sysfs(529).to_string(), "529 (sysfs)");
        let chardev = GpioLine::Chardev {
            chip: "pinctrl-bcm2711".into(),
            line: 17,
        };
        assert_eq!(chardev.to_string(), "pinctrl-bcm2711:17");
    }

    #[test]
    fn test_ptt_parse_unknown_method_errors() {
        let err = PttConfig::parse("carrier-pigeon").unwrap_err();
        assert!(err.to_string().contains("carrier-pigeon"));
        assert!(err.to_string().contains("none"));
        assert!(
            err.to_string()
                .contains("\"cm108:<hidraw-path>[:<gpio 1-8>]\""),
            "{err}"
        );

        // A bare `cm108` has no device: the unknown-method error, like `gpio`.
        let err = PttConfig::parse("cm108").unwrap_err();
        assert!(err.to_string().contains("unknown PTT method"), "{err}");
    }

    // ── COP-52: cm108:<hidraw-path>[:<gpio>] ────────────────────────────

    fn cm108(device: &str, gpio: u8) -> PttConfig {
        PttConfig::Cm108 {
            device: device.to_string(),
            gpio,
        }
    }

    #[test]
    fn test_ptt_parse_cm108_default_gpio() {
        assert_eq!(
            PttConfig::parse("cm108:/dev/hidraw0").unwrap(),
            cm108("/dev/hidraw0", 3)
        );
        assert_eq!(
            PttConfig::parse("CM108:/dev/hidraw0").unwrap(),
            cm108("/dev/hidraw0", 3)
        );
    }

    #[test]
    fn test_ptt_parse_cm108_explicit_gpio() {
        assert_eq!(
            PttConfig::parse("cm108:/dev/hidraw0:4").unwrap(),
            cm108("/dev/hidraw0", 4)
        );
        assert_eq!(
            PttConfig::parse("cm108:/dev/a:b:3").unwrap(),
            cm108("/dev/a:b", 3)
        );
    }

    #[test]
    fn test_ptt_parse_cm108_rejects_a_missing_device() {
        for method in ["cm108:", "cm108::3"] {
            let err = PttConfig::parse(method).unwrap_err().to_string();
            assert!(err.contains("is missing the device"), "{method}: {err}");
            assert!(
                err.contains("cm108:<hidraw-path>[:<gpio 1-8>]"),
                "{method}: {err}"
            );
        }
    }

    #[test]
    fn test_ptt_parse_cm108_rejects_a_bad_gpio() {
        for method in [
            "cm108:/dev/hidraw0:0",
            "cm108:/dev/hidraw0:9",
            "cm108:/dev/hidraw0:x",
            "cm108:/dev/hidraw0:",
            "cm108:/dev/hidraw0:+3",
            "cm108:/dev/hidraw0:300",
        ] {
            let err = PttConfig::parse(method).unwrap_err().to_string();
            assert!(err.contains("invalid CM108 GPIO"), "{method}: {err}");
            assert!(
                err.contains("expected a number from 1 to 8"),
                "{method}: {err}"
            );
        }
        assert_eq!(
            PttConfig::parse("cm108:/dev/hidraw0:9")
                .unwrap_err()
                .to_string(),
            "invalid CM108 GPIO \"9\" in \"cm108:/dev/hidraw0:9\"; expected a number from 1 to 8 \
             (most interfaces use 3)"
        );
    }

    // ── COP-52: [radio] ptt_invert ──────────────────────────────────────

    #[test]
    fn ptt_invert_defaults_to_false_and_parses() {
        assert!(!RadioConfig::default().ptt_invert);
        let config: DaemonConfig = toml::from_str("[radio]\nptt_method = \"none\"\n").unwrap();
        assert!(!config.radio.ptt_invert, "absent key keeps the default");
        let config: DaemonConfig = toml::from_str("[radio]\nptt_invert = true\n").unwrap();
        assert!(config.radio.ptt_invert);
    }

    #[test]
    fn applies_ptt_invert_only_to_line_backends() {
        for method in ["serial:/dev/ttyUSB0:rts", "gpio:17", "cm108:/dev/hidraw0"] {
            assert!(
                PttConfig::parse(method).unwrap().applies_ptt_invert(),
                "{method}"
            );
        }
        for method in ["none", "vox", "rigctld"] {
            assert!(
                !PttConfig::parse(method).unwrap().applies_ptt_invert(),
                "{method}"
            );
        }
    }

    #[test]
    fn ptt_invert_warning_names_the_method() {
        let radio = |method: &str, ptt_invert: bool| RadioConfig {
            ptt_method: method.to_string(),
            ptt_invert,
            ..RadioConfig::default()
        };
        assert_eq!(
            radio("rigctld", true).ptt_invert_warning().as_deref(),
            Some(
                "[radio] ptt_invert = true has no effect with ptt_method \"rigctld\"; it applies \
                 to gpio and cm108 PTT"
            )
        );
        assert_eq!(radio("cm108:/dev/hidraw0", true).ptt_invert_warning(), None);
        assert_eq!(radio("rigctld", false).ptt_invert_warning(), None);
    }

    #[test]
    fn ptt_invert_error_refuses_only_inverted_serial_ptt() {
        let radio = |method: &str, ptt_invert: bool| RadioConfig {
            ptt_method: method.to_string(),
            ptt_invert,
            ..RadioConfig::default()
        };
        for method in ["serial:/dev/ttyUSB0:dtr", "serial:/dev/ttyUSB0:rts"] {
            let error = radio(method, true)
                .ptt_invert_error()
                .unwrap_or_else(|| panic!("{method} with ptt_invert must be refused"));
            assert!(error.contains(&format!("{method:?}")), "{error}");
            assert!(error.contains("left keyed after coppad exits"), "{error}");
            assert_eq!(radio(method, false).ptt_invert_error(), None);
        }
        for method in ["gpio:529", "cm108:/dev/hidraw0", "none", "vox", "rigctld"] {
            assert_eq!(radio(method, true).ptt_invert_error(), None, "{method}");
        }
        // An unparsable method reports its own error, not this one.
        assert_eq!(radio("serial", true).ptt_invert_error(), None);
    }

    #[test]
    fn test_radio_config_ptt_config_helper() {
        let radio = RadioConfig {
            ptt_method: "gpio:4".to_string(),
            ..RadioConfig::default()
        };
        assert_eq!(
            radio.ptt_config().unwrap(),
            PttConfig::Gpio {
                line: GpioLine::Sysfs(4)
            }
        );
    }

    // ── COP-40: [radio] frequency_hz / band ─────────────────────────────

    #[test]
    fn radio_defaults_carry_no_frequency_source() {
        let radio = RadioConfig::default();
        assert!(radio.frequency_hz.is_none());
        assert!(radio.band.is_none());
        assert_eq!(
            radio.frequency_config().unwrap(),
            FrequencyConfig::default()
        );
    }

    #[test]
    fn frequency_hz_parses_from_toml() {
        let config: DaemonConfig = toml::from_str("[radio]\nfrequency_hz = 144500000\n").unwrap();
        assert_eq!(config.radio.frequency_hz, Some(144_500_000));
        assert_eq!(
            config.radio.frequency_config().unwrap().stated_hz,
            Some(144_500_000)
        );
    }

    #[test]
    fn band_label_parses_from_toml_case_insensitively() {
        let config: DaemonConfig = toml::from_str("[radio]\nband = \"2M\"\n").unwrap();
        assert_eq!(config.radio.band.as_deref(), Some("2M"));
        let parsed = config.radio.frequency_config().unwrap();
        assert_eq!(parsed.band.unwrap().label, "2m");
    }

    #[test]
    fn band_typo_is_a_hard_error() {
        let radio = RadioConfig {
            band: Some("21m".into()),
            ..RadioConfig::default()
        };
        let err = radio.frequency_config().unwrap_err();
        assert!(err.contains("invalid [radio] band \"21m\""), "{err}");
        assert!(err.contains("expected an amateur band label"), "{err}");
    }

    #[test]
    fn frequency_zero_is_a_hard_error() {
        let radio = RadioConfig {
            frequency_hz: Some(0),
            ..RadioConfig::default()
        };
        let err = radio.frequency_config().unwrap_err();
        assert!(
            err.contains("must be a positive dial frequency in Hz"),
            "{err}"
        );
    }

    #[test]
    fn frequency_above_30_ghz_is_a_hard_error() {
        let radio = RadioConfig {
            frequency_hz: Some(30_000_000_001),
            ..RadioConfig::default()
        };
        let err = radio.frequency_config().unwrap_err();
        assert!(err.contains("[radio] frequency_hz"), "{err}");
    }

    #[test]
    fn contradictory_frequency_and_band_is_a_hard_error() {
        let radio = RadioConfig {
            frequency_hz: Some(14_074_000),
            band: Some("2m".into()),
            ..RadioConfig::default()
        };
        let err = radio.frequency_config().unwrap_err();
        assert!(
            err.contains("[radio] frequency_hz = 14074000 lies outside band \"2m\""),
            "{err}"
        );
    }

    #[test]
    fn consistent_frequency_and_band_is_accepted() {
        let radio = RadioConfig {
            frequency_hz: Some(144_500_000),
            band: Some("2m".into()),
            ..RadioConfig::default()
        };
        let parsed = radio.frequency_config().unwrap();
        assert_eq!(parsed.stated_hz, Some(144_500_000));
        assert_eq!(parsed.band.unwrap().label, "2m");
    }

    #[test]
    fn frequency_config_defaults_to_absent_toml_override() {
        let config: DaemonConfig = toml::from_str("[radio]\nptt_method = \"none\"\n").unwrap();
        assert!(config.radio.frequency_hz.is_none());
        assert!(config.radio.band.is_none());
        let config: DaemonConfig =
            toml::from_str("[radio]\nfrequency_hz = 50313000\nband = \"6m\"\n").unwrap();
        let parsed = config.radio.frequency_config().unwrap();
        assert_eq!(parsed.stated_hz, Some(50_313_000));
        assert_eq!(parsed.band.unwrap().label, "6m");
    }

    #[test]
    fn ptt_guardian_defaults_on_and_can_be_disabled() {
        assert!(RadioConfig::default().ptt_guardian);
        let config: DaemonConfig = toml::from_str("[radio]\nptt_method = \"none\"\n").unwrap();
        assert!(config.radio.ptt_guardian, "absent key keeps the default");
        let config: DaemonConfig = toml::from_str("[radio]\nptt_guardian = false\n").unwrap();
        assert!(!config.radio.ptt_guardian);
    }

    #[test]
    fn test_turnaround_defaults_to_500_ms() {
        assert_eq!(DaemonConfig::default().radio.turnaround_ms, 500);
    }

    #[test]
    fn test_turnaround_toml_override() {
        let config: DaemonConfig = toml::from_str("[radio]\nturnaround_ms = 750").unwrap();
        assert_eq!(config.radio.turnaround_ms, 750);
    }

    #[test]
    fn test_turnaround_warning_when_not_above_the_tail() {
        let short = RadioConfig {
            turnaround_ms: 100,
            ..Default::default()
        };
        let warning = short
            .turnaround_warning()
            .expect("100 ms <= 200 ms tail warns");
        assert!(warning.contains("turnaround_ms (100)"), "{warning}");
        assert!(warning.contains("ptt_tail_delay_ms (200)"), "{warning}");

        let disabled = RadioConfig {
            turnaround_ms: 0,
            ..Default::default()
        };
        assert!(disabled.turnaround_warning().is_some());

        let equal = RadioConfig {
            turnaround_ms: 200,
            ptt_tail_delay_ms: 200,
            ..Default::default()
        };
        assert!(
            equal.turnaround_warning().is_some(),
            "a turnaround equal to the tail leaves no margin"
        );
    }

    #[test]
    fn test_turnaround_warning_absent_at_defaults() {
        assert_eq!(RadioConfig::default().turnaround_warning(), None);
    }

    #[test]
    fn cop84_station_id_cwid_defaults_to_host_at_20_wpm() {
        let station_id = StationIdConfig::default();
        assert_eq!(station_id.cwid, CwIdPolicy::Host);
        assert_eq!(station_id.cwid_wpm, 20);
        assert!(!RadioConfig::default().host_rig_control);
        assert_eq!(DaemonConfig::default().check_station_id(), Ok(()));
    }

    #[test]
    fn cop84_cwid_parses_the_three_policies_and_names_them_on_error() {
        for (text, policy) in [
            ("host", CwIdPolicy::Host),
            ("always", CwIdPolicy::Always),
            ("never", CwIdPolicy::Never),
        ] {
            let config: DaemonConfig =
                toml::from_str(&format!("[station_id]\ncwid = \"{text}\"\n")).unwrap();
            assert_eq!(config.station_id.cwid, policy);
            assert_eq!(policy.as_str(), text);
        }
        let err = toml::from_str::<DaemonConfig>("[station_id]\ncwid = \"yes\"\n")
            .unwrap_err()
            .to_string();
        for needle in ["cwid", "host", "always", "never"] {
            assert!(err.contains(needle), "{needle:?} missing from {err:?}");
        }
    }

    #[test]
    fn cop84_check_station_id_limits_cwid_wpm_to_10_through_20() {
        let with_wpm = |wpm: u32| {
            let mut config = DaemonConfig::default();
            config.station_id.cwid_wpm = wpm;
            config.check_station_id()
        };
        assert_eq!(with_wpm(10), Ok(()));
        assert_eq!(with_wpm(20), Ok(()));
        assert!(with_wpm(9).is_err());
        assert!(with_wpm(21).is_err());
        assert_eq!(
            with_wpm(25).unwrap_err(),
            "[station_id] cwid_wpm = 25 is outside 10-20; 47 CFR 97.119(b)(1) caps an \
             automatic CW ID at 20 WPM"
        );
    }

    /// Shared CLI and daemon timing bounds, including saturating delay sums.
    #[test]
    fn cop333_check_ptt_timing_matches_the_coppad_rule() {
        assert_eq!(check_ptt_timing(1, 0, 0), Ok(()));
        assert_eq!(check_ptt_timing(3600, 0, 0), Ok(()));
        assert_eq!(check_ptt_timing(30, 29_799, 200), Ok(()));
        for max in [0, 3601, u64::MAX] {
            assert_eq!(
                check_ptt_timing(max, 0, 0),
                Err(PttTimingError::LimitOutOfRange)
            );
        }
        assert_eq!(
            check_ptt_timing(0, 45_000, 0),
            Err(PttTimingError::LimitOutOfRange)
        );
        assert_eq!(
            check_ptt_timing(30, 29_800, 200),
            Err(PttTimingError::DelaysFillLimit {
                delays_ms: 30_000,
                limit_ms: 30_000
            })
        );
        assert_eq!(
            check_ptt_timing(30, u64::MAX, 200),
            Err(PttTimingError::DelaysFillLimit {
                delays_ms: u64::MAX,
                limit_ms: 30_000
            })
        );
    }

    /// COP-321: a zero key-down limit cancels every transmission at once, and
    /// an absurd one overflows the event loop's deadline arithmetic.
    #[test]
    fn cop321_max_tx_duration_must_be_1_through_3600() {
        let with_max = |max: u64| {
            let mut config = DaemonConfig::default();
            config.radio.max_tx_duration_s = max;
            config.check_radio_timing()
        };
        assert_eq!(with_max(1), Ok(()));
        assert_eq!(with_max(3600), Ok(()));
        assert_eq!(
            with_max(0).unwrap_err(),
            "[radio] max_tx_duration_s = 0 is outside 1-3600"
        );
        assert_eq!(
            with_max(3601).unwrap_err(),
            "[radio] max_tx_duration_s = 3601 is outside 1-3600"
        );
        assert_eq!(
            with_max(u64::MAX).unwrap_err(),
            format!("[radio] max_tx_duration_s = {} is outside 1-3600", u64::MAX)
        );
        assert_eq!(DaemonConfig::default().check_radio_timing(), Ok(()));
    }

    /// COP-321: PTT delays that fill the key-down limit key a silent carrier.
    /// The rule is strict, its sum saturates, and the range check runs first.
    #[test]
    fn cop321_ptt_delays_must_be_less_than_max_tx_duration() {
        let with = |pre: u64, tail: u64, max: u64| {
            let mut config = DaemonConfig::default();
            config.radio.ptt_pre_delay_ms = pre;
            config.radio.ptt_tail_delay_ms = tail;
            config.radio.max_tx_duration_s = max;
            config.check_radio_timing()
        };
        assert_eq!(
            with(45_000, 200, 30).unwrap_err(),
            "[radio] ptt_pre_delay_ms (45000) + ptt_tail_delay_ms (200) = 45200 ms must be \
             less than [radio] max_tx_duration_s (30 s = 30000 ms)"
        );
        assert_eq!(
            with(29_800, 200, 30).unwrap_err(),
            "[radio] ptt_pre_delay_ms (29800) + ptt_tail_delay_ms (200) = 30000 ms must be \
             less than [radio] max_tx_duration_s (30 s = 30000 ms)"
        );
        assert_eq!(with(29_799, 200, 30), Ok(()));
        assert_eq!(
            with(0, 30_000, 30).unwrap_err(),
            "[radio] ptt_pre_delay_ms (0) + ptt_tail_delay_ms (30000) = 30000 ms must be \
             less than [radio] max_tx_duration_s (30 s = 30000 ms)"
        );
        assert_eq!(
            with(u64::MAX, 200, 30).unwrap_err(),
            format!(
                "[radio] ptt_pre_delay_ms ({max}) + ptt_tail_delay_ms (200) = {max} ms must \
                 be less than [radio] max_tx_duration_s (30 s = 30000 ms)",
                max = u64::MAX
            )
        );
        assert_eq!(
            with(50, 200, 0).unwrap_err(),
            "[radio] max_tx_duration_s = 0 is outside 1-3600"
        );
    }

    /// COP-321: startup and SIGHUP reload refuse bad PTT timing with the same
    /// text, and the defaults pass all three gates.
    #[test]
    fn cop321_reload_gate_refuses_bad_radio_timing() {
        let config = DaemonConfig::default();
        assert_eq!(config.check_radio_timing(), Ok(()));
        assert_eq!(config.check_for_run(), Ok(()));
        assert_eq!(config.check_for_reload(), Ok(()));

        let mut zero = DaemonConfig::default();
        zero.radio.max_tx_duration_s = 0;
        let mut long_pre = DaemonConfig::default();
        long_pre.radio.ptt_pre_delay_ms = 45_000;
        for config in [zero, long_pre] {
            let err = config.check_radio_timing();
            assert!(err.is_err());
            assert_eq!(config.check_for_run(), err);
            assert_eq!(config.check_for_reload(), err);
        }
    }

    #[test]
    fn cop84_example_config_sets_the_cwid_keys_under_station_id() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../coppad.toml.example");
        let text = std::fs::read_to_string(path).unwrap();
        let value: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(value["station_id"]["cwid"].as_str(), Some("host"));
        assert_eq!(value["station_id"]["cwid_wpm"].as_integer(), Some(20));
        assert_eq!(value["radio"]["host_rig_control"].as_bool(), Some(false));
        let config: DaemonConfig = toml::from_str(&text).unwrap();
        assert_eq!(config.station_id.cwid, CwIdPolicy::Host);
        assert!(!config.radio.host_rig_control);
    }

    #[test]
    fn test_example_config_documents_turnaround_under_radio() {
        // Read at runtime rather than `include_str!`, which would make the
        // crate unpackable without the workspace-root example file.
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../coppad.toml.example");
        let text = std::fs::read_to_string(path).unwrap();

        let value: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(
            value["radio"]["turnaround_ms"].as_integer(),
            Some(500),
            "coppad.toml.example must set [radio] turnaround_ms = 500"
        );

        // The key lives only in [radio]: no stray (dead) copy anywhere else,
        // commented or not.
        let mut table = String::new();
        for line in text.lines() {
            let trimmed = line.trim_start_matches('#').trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains(' ') {
                table = trimmed.to_string();
            }
            if trimmed.starts_with("turnaround_ms") {
                assert_eq!(
                    table, "[radio]",
                    "turnaround_ms line outside [radio]: {line:?}"
                );
            }
        }

        let config: DaemonConfig = toml::from_str(&text).unwrap();
        assert_eq!(config.radio.turnaround_ms, 500);
    }

    // ── COP-69: [session] max_codewords_per_frame ────────────────────

    #[test]
    fn session_max_codewords_per_frame_validates_range() {
        for valid in [1u8, 4, 8] {
            let config: DaemonConfig =
                toml::from_str(&format!("[session]\nmax_codewords_per_frame = {valid}")).unwrap();
            config.check_session().expect("1..=8 must validate");
        }
        for invalid in [0u8, 9, 255] {
            let config: DaemonConfig =
                toml::from_str(&format!("[session]\nmax_codewords_per_frame = {invalid}")).unwrap();
            let err = config.check_session().unwrap_err();
            assert!(
                err.contains(&format!(
                    "invalid [session] max_codewords_per_frame ({invalid}); must be 1..=8"
                )),
                "the key and value must be named: {err}"
            );
        }
    }

    #[test]
    fn session_defaults_to_eight() {
        assert_eq!(
            DaemonConfig::default().session.max_codewords_per_frame,
            8,
            "the negotiated-capability gate carries the risk; the throughput \
             model is calibrated at 8"
        );
        assert!(DaemonConfig::default().check_session().is_ok());
    }

    /// Back-compat: every config written before COP-69 has no `[session]`
    /// section and must keep parsing to the default.
    #[test]
    fn session_section_absent_still_parses() {
        let config: DaemonConfig = toml::from_str("").unwrap();
        assert_eq!(config.session.max_codewords_per_frame, 8);
        assert!(config.check_session().is_ok());
    }

    /// The shipped example file parses and its `[session]` key is real (not
    /// commented out).
    #[test]
    fn example_config_session_section_parses() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../coppad.toml.example");
        let text = std::fs::read_to_string(path).unwrap();
        let config: DaemonConfig = toml::from_str(&text).unwrap();
        assert_eq!(config.session.max_codewords_per_frame, 8);
        assert!(config.check_session().is_ok());
    }

    // ── COP-49: config discovery ─────────────────────────────────────

    /// A uniquely named directory under the system temp dir, removed on drop.
    struct ScratchDir(PathBuf);

    impl ScratchDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "coppa-config-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create scratch directory");
            Self(path)
        }

        /// Write `contents` to `name` (which may contain subdirectories).
        fn write(&self, name: &str, contents: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).expect("create parent directory");
            std::fs::write(&path, contents).expect("write scratch file");
            path
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            #[cfg(unix)]
            {
                // Restore any permissions a test removed, so cleanup works.
                use std::os::unix::fs::PermissionsExt;
                fn unlock(dir: &Path) {
                    let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755));
                    if let Ok(entries) = std::fs::read_dir(dir) {
                        for entry in entries.flatten() {
                            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                                unlock(&entry.path());
                            }
                        }
                    }
                }
                unlock(&self.0);
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn unix_env(home: Option<&str>, xdg: Option<&str>) -> ConfigEnv {
        ConfigEnv {
            windows: false,
            home: home.map(OsString::from),
            xdg_config_home: xdg.map(OsString::from),
            appdata: Some(OsString::from("C:\\ignored")),
        }
    }

    fn user_candidate(dir: &str) -> PathBuf {
        Path::new(dir).join("coppa").join(CONFIG_FILE_NAME)
    }

    const GOOD: &str = "0123456789abcdef0123456789abcdef";

    /// A config with `[host] websocket_enabled = true` and the given token
    /// and allowlist (COP-53).
    fn ws(token: Option<&str>, origins: &[&str]) -> DaemonConfig {
        let mut config = DaemonConfig::default();
        config.host.websocket_enabled = true;
        config.host.websocket_token = token.map(|t| SecretToken(t.to_string()));
        config.host.websocket_allowed_origins = origins.iter().map(|o| o.to_string()).collect();
        config
    }

    #[test]
    fn websocket_auth_defaults_to_no_token_and_no_origins() {
        let host = HostConfig::default();
        assert_eq!(host.websocket_token, None);
        assert!(host.websocket_allowed_origins.is_empty());
    }

    /// COP-97: the ARDOP interface defaults off with the ardopcf-convention
    /// ports 8515/8516, so every existing config file keeps its exact
    /// behaviour.
    #[cfg(feature = "ardop")]
    #[test]
    fn ardop_defaults_are_off_with_8515_8516() {
        let host = HostConfig::default();
        assert!(!host.ardop_enabled);
        assert_eq!(host.ardop_command_port, 8515);
        assert_eq!(host.ardop_data_port, 8516);
    }

    /// COP-97: the three keys parse from a `[host]` section, and an unknown
    /// key is still rejected (`deny_unknown_fields`, COP-36 behaviour
    /// unchanged).
    #[cfg(feature = "ardop")]
    #[test]
    fn ardop_keys_parse_and_unknown_keys_still_rejected() {
        let config: DaemonConfig = toml::from_str(
            "[host]\nardop_enabled = true\nardop_command_port = 8515\nardop_data_port = 8516\n",
        )
        .unwrap();
        assert!(config.host.ardop_enabled);
        assert_eq!(config.host.ardop_command_port, 8515);
        assert_eq!(config.host.ardop_data_port, 8516);

        let err = toml::from_str::<DaemonConfig>("[host]\nardop_port = 1\n").unwrap_err();
        assert!(
            err.to_string().contains("ardop_port"),
            "the typo'd key must be named: {err}"
        );
    }

    /// COP-97: an enabled ARDOP interface refuses to start in a build
    /// without the feature (the `check_websocket_built` precedent).
    #[test]
    fn check_ardop_built_gates_an_enabled_config() {
        let mut config = DaemonConfig::default();
        assert_eq!(config.check_ardop_built(false), Ok(()));
        config.host.ardop_enabled = true;
        let err = config.check_ardop_built(false).unwrap_err();
        assert!(err.contains("ardop feature"), "{err}");
        assert_eq!(config.check_ardop_built(true), Ok(()));
    }

    /// COP-140: the mDNS key's startup checks, in order.
    fn mdns_config(bind_address: &str) -> DaemonConfig {
        let mut config = ws(Some(GOOD), &[]);
        config.host.mdns_enabled = true;
        config.host.bind_address = bind_address.to_string();
        config
    }

    #[test]
    fn check_mdns_passes_when_disabled() {
        let config = DaemonConfig::default();
        assert_eq!(config.check_mdns(false), Ok(()));
        assert_eq!(config.check_mdns(true), Ok(()));
    }

    #[test]
    fn check_mdns_refuses_a_build_without_the_feature() {
        assert_eq!(
            mdns_config("0.0.0.0").check_mdns(false),
            Err(
                "[host] mdns_enabled = true is set, but this coppad was built without the \
                 mdns feature and advertises nothing; rebuild with --features mdns, or set \
                 mdns_enabled = false"
                    .to_string()
            )
        );
    }

    #[test]
    fn check_mdns_needs_the_websocket_listener() {
        let mut config = mdns_config("0.0.0.0");
        config.host.websocket_enabled = false;
        assert_eq!(
            config.check_mdns(true),
            Err(
                "[host] mdns_enabled = true needs [host] websocket_enabled = true: coppad \
                 advertises its WebSocket port (the operator page and /health) and nothing else"
                    .to_string()
            )
        );
    }

    #[test]
    fn check_mdns_refuses_a_loopback_bind_address() {
        // No websocket_bind_address: WebSocket inherits bind_address.
        for bind in ["127.0.0.1", "127.0.0.2", "::1", "[::1]", "::ffff:127.0.0.1"] {
            assert_eq!(
                mdns_config(bind).check_mdns(true),
                Err(crate::mdns::unreachable_bind_address("bind_address", bind)),
                "{bind}"
            );
        }
        let err = mdns_config("127.0.0.1").check_mdns(true).unwrap_err();
        assert!(
            err.starts_with(
                "[host] mdns_enabled = true needs a WebSocket bind address other hosts can \
                 reach, but bind_address = \"127.0.0.1\" is loopback. Set \
                 websocket_bind_address = \"0.0.0.0\""
            ),
            "{err}"
        );
        for bind in ["0.0.0.0", "[::]", "192.168.1.20"] {
            assert_eq!(mdns_config(bind).check_mdns(true), Ok(()), "{bind}");
        }
        // A host name: the bound-address check in run mode decides it.
        assert_eq!(mdns_config("localhost").check_mdns(true), Ok(()));
    }

    /// COP-303 (AC9): mDNS judges the WebSocket listener's own address, so
    /// the shared address can stay on loopback, and a loopback override is
    /// refused whatever the shared address is.
    #[test]
    fn check_mdns_uses_the_websocket_bind_address() {
        let mut lan = mdns_config("127.0.0.1");
        lan.host.websocket_bind_address = Some("0.0.0.0".to_string());
        assert_eq!(lan.check_mdns(true), Ok(()));
        for override_address in ["[::]", "192.168.1.20"] {
            lan.host.websocket_bind_address = Some(override_address.to_string());
            assert_eq!(lan.check_mdns(true), Ok(()), "{override_address}");
        }

        for bind in ["0.0.0.0", "[::]", "192.168.1.20"] {
            for override_address in ["127.0.0.1", "[::1]", "::ffff:127.0.0.1"] {
                let mut config = mdns_config(bind);
                config.host.websocket_bind_address = Some(override_address.to_string());
                assert_eq!(
                    config.check_mdns(true),
                    Err(crate::mdns::unreachable_bind_address(
                        "websocket_bind_address",
                        override_address
                    )),
                    "{bind} / {override_address}"
                );
            }
        }
        let mut config = mdns_config("0.0.0.0");
        config.host.websocket_bind_address = Some("127.0.0.1".to_string());
        assert_eq!(
            config.check_mdns(true).unwrap_err(),
            "[host] mdns_enabled = true needs a WebSocket bind address other hosts can reach, \
             but websocket_bind_address = \"127.0.0.1\" is loopback. Set \
             websocket_bind_address = \"0.0.0.0\" or this host's LAN address on a trusted, \
             firewalled network"
        );
        // A host-name override is left to the bound-address check, as before.
        config.host.websocket_bind_address = Some("localhost".to_string());
        assert_eq!(config.check_mdns(true), Ok(()));
    }

    /// COP-303 (AC1): an explicit `websocket_bind_address` wins over the
    /// shared `bind_address` and survives a print-and-parse round trip.
    #[test]
    fn websocket_bind_address_overrides_the_shared_address() {
        let parsed: DaemonConfig = toml::from_str(
            "[host]\nbind_address = \"127.0.0.1\"\nwebsocket_bind_address = \"0.0.0.0\"\n",
        )
        .unwrap();
        assert_eq!(parsed.host.bind_address, "127.0.0.1");
        assert_eq!(
            parsed.host.websocket_bind_address.as_deref(),
            Some("0.0.0.0")
        );
        assert_eq!(
            parsed.host.websocket_bind_setting(),
            ("websocket_bind_address", "0.0.0.0")
        );

        let printed = toml::to_string(&parsed).unwrap();
        assert!(
            printed.contains("websocket_bind_address = \"0.0.0.0\""),
            "{printed}"
        );
        let reparsed: DaemonConfig = toml::from_str(&printed).unwrap();
        assert_eq!(
            reparsed.host.websocket_bind_setting(),
            ("websocket_bind_address", "0.0.0.0")
        );
        assert_eq!(reparsed.host.bind_address, "127.0.0.1");

        // Bracketed IPv6 keeps the shared key's syntax.
        let ipv6: DaemonConfig =
            toml::from_str("[host]\nwebsocket_bind_address = \"[::]\"\n").unwrap();
        assert_eq!(
            ipv6.host.websocket_bind_setting(),
            ("websocket_bind_address", "[::]")
        );
        // Still strict: a misspelled key is refused, naming it.
        let err = toml::from_str::<DaemonConfig>("[host]\nwebsocket_bind_addr = \"0.0.0.0\"\n")
            .unwrap_err();
        assert!(err.to_string().contains("websocket_bind_addr"), "{err}");
    }

    /// COP-303 (AC2): a legacy config with only `bind_address` gives that
    /// address to WebSocket too, and the default omits the optional key and
    /// keeps WebSocket on loopback.
    #[test]
    fn websocket_bind_address_inherits_the_shared_address() {
        let legacy: DaemonConfig = toml::from_str("[host]\nbind_address = \"0.0.0.0\"\n").unwrap();
        assert_eq!(legacy.host.websocket_bind_address, None);
        assert_eq!(
            legacy.host.websocket_bind_setting(),
            ("bind_address", "0.0.0.0")
        );

        let default = DaemonConfig::default();
        assert_eq!(default.host.websocket_bind_address, None);
        assert_eq!(
            default.host.websocket_bind_setting(),
            ("bind_address", "127.0.0.1")
        );
        let printed = toml::to_string(&default).unwrap();
        assert!(!printed.contains("websocket_bind_address"), "{printed}");
        assert!(
            printed.contains("bind_address = \"127.0.0.1\""),
            "{printed}"
        );
    }

    /// COP-176 (AC3): the address-origin rule is off unless set, and a reload
    /// that changes it is restart-only (the WebSocket server holds its WsAuth).
    #[test]
    fn address_origin_defaults_off_and_is_restart_only() {
        let parsed: DaemonConfig =
            toml::from_str("[host]\nwebsocket_enabled = false\nwebsocket_allowed_origins = []\n")
                .unwrap();
        assert!(!parsed.host.websocket_allow_address_origin);
        assert!(!HostConfig::default().websocket_allow_address_origin);
        let on: DaemonConfig =
            toml::from_str("[host]\nwebsocket_allow_address_origin = true\n").unwrap();
        assert!(on.host.websocket_allow_address_origin);
        assert!(!RELOADABLE_KEYS.contains(&("host", "websocket_allow_address_origin")));

        let running = DaemonConfig::default();
        let mut file = DaemonConfig::default();
        file.host.websocket_allow_address_origin = true;
        let plan = plan_reload(&running, &file).unwrap();
        assert!(plan.applied.is_empty(), "{:?}", plan.applied);
        assert_eq!(
            plan.restart_required,
            ["[host] websocket_allow_address_origin"]
        );
        assert!(!plan.effective.host.websocket_allow_address_origin);

        let plan = plan_reload(&file, &running).unwrap();
        assert_eq!(
            plan.restart_required,
            ["[host] websocket_allow_address_origin"]
        );
        assert!(plan.effective.host.websocket_allow_address_origin);
    }

    /// COP-303 (AC3): a reload keeps the running WebSocket address and lists
    /// an override change as restart-only.
    #[test]
    fn websocket_bind_address_is_restart_only() {
        let running = DaemonConfig::default();
        let mut file = DaemonConfig::default();
        file.host.websocket_bind_address = Some("0.0.0.0".to_string());
        let plan = plan_reload(&running, &file).unwrap();
        assert!(plan.applied.is_empty(), "{:?}", plan.applied);
        assert_eq!(plan.restart_required, ["[host] websocket_bind_address"]);
        assert_eq!(plan.effective.host.websocket_bind_address, None);
        assert_eq!(
            plan.effective.host.websocket_bind_setting(),
            ("bind_address", "127.0.0.1")
        );
        assert!(!RELOADABLE_KEYS.contains(&("host", "websocket_bind_address")));

        // Removing a running override is restart-only as well.
        let plan = plan_reload(&file, &running).unwrap();
        assert!(plan.applied.is_empty(), "{:?}", plan.applied);
        assert_eq!(plan.restart_required, ["[host] websocket_bind_address"]);
        assert_eq!(
            plan.effective.host.websocket_bind_address.as_deref(),
            Some("0.0.0.0")
        );
    }

    #[test]
    fn mdns_enabled_defaults_to_false_and_round_trips() {
        assert!(!DaemonConfig::default().host.mdns_enabled);
        let parsed: DaemonConfig = toml::from_str("[host]\nmdns_enabled = true\n").unwrap();
        assert!(parsed.host.mdns_enabled);
        let printed = toml::to_string(&parsed).unwrap();
        let reparsed: DaemonConfig = toml::from_str(&printed).unwrap();
        assert!(reparsed.host.mdns_enabled);
        let err =
            toml::from_str::<DaemonConfig>("[host]\nmdns_enabled = true\nmdns_name = \"x\"\n")
                .unwrap_err();
        assert!(err.to_string().contains("mdns_name"), "{err}");
    }

    #[test]
    fn secret_token_debug_never_shows_the_value() {
        let config = ws(Some(GOOD), &[]);
        let debug = format!("{:?}", config.host);
        assert!(!debug.contains(GOOD), "{debug}");
        assert!(debug.contains("<redacted>"), "{debug}");
    }

    #[test]
    fn check_websocket_auth_skips_a_disabled_websocket() {
        let mut config = ws(None, &["*"]);
        config.host.websocket_enabled = false;
        assert_eq!(config.check_websocket_auth(), Ok(()));
    }

    #[test]
    fn check_websocket_auth_requires_a_token_when_enabled() {
        let err = ws(None, &[]).check_websocket_auth().unwrap_err();
        assert!(
            err.starts_with("[host] websocket_enabled = true requires [host] websocket_token"),
            "{err}"
        );
        assert!(err.contains("openssl rand -hex 32"), "{err}");
    }

    #[test]
    fn check_websocket_auth_rejects_a_short_token() {
        let err = ws(Some("0123456789abcde"), &[])
            .check_websocket_auth()
            .unwrap_err();
        assert!(
            err.starts_with("[host] websocket_token is 15 characters long"),
            "{err}"
        );
        assert!(err.contains("at least 16"), "{err}");
        assert_eq!(
            ws(Some("0123456789abcdef"), &[]).check_websocket_auth(),
            Ok(())
        );
    }

    #[test]
    fn check_websocket_auth_rejects_token_characters_outside_unreserved() {
        for bad in ['\u{20}', '&', '#', '%', '+', '/', 'é'] {
            let token: String = std::iter::once(bad)
                .chain(std::iter::repeat_n('a', 19))
                .collect();
            let err = ws(Some(&token), &[]).check_websocket_auth().unwrap_err();
            assert!(
                err.starts_with("[host] websocket_token may contain only"),
                "{bad:?}: {err}"
            );
            assert!(!err.contains(&token), "the error must not echo the token");
        }
        assert_eq!(ws(Some(GOOD), &[]).check_websocket_auth(), Ok(()));
        assert_eq!(
            ws(Some("abc-def.ghi_jkl~mno"), &[]).check_websocket_auth(),
            Ok(())
        );
    }

    #[test]
    fn check_websocket_auth_rejects_the_token_the_docs_once_published() {
        // Public since 638ee1a. Keep this literal so the digest gate cannot drift.
        // gitleaks:allow
        let published = "3f9c0e5b7a2d4c1e8f6a0b9d2c7e4a1f5b8d0c3e6a9f2b5d8c1e4a7f0b3d6c9e";
        let config = ws(Some(published), &[]);
        let err = config.check_websocket_auth().unwrap_err();
        assert!(
            err.starts_with("[host] websocket_token is an example value published"),
            "{err}"
        );
        assert!(err.contains("openssl rand -hex 32"), "{err}");
        assert!(!err.contains(published));
        assert_eq!(config.check_for_run(), Err(err.clone()));
        assert_eq!(config.check_for_reload(), Err(err));
        assert_eq!(ws(Some(GOOD), &[]).check_websocket_auth(), Ok(()));
    }

    #[test]
    fn docs_never_print_a_websocket_token_coppad_accepts() {
        const PLACEHOLDER: &str = "paste the output of openssl rand -hex 32 here";
        let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
        for name in [
            "docs/OPERATING.md",
            "coppad.toml.example",
            "docs/tutorials/raspberry-pi-install.md",
        ] {
            let doc = std::fs::read_to_string(format!("{root}/{name}")).unwrap();
            let mut count = 0;
            for line in doc.lines() {
                let line = line.trim_start().trim_start_matches('#').trim();
                if let Some(value) = line.strip_prefix("websocket_token = \"") {
                    count += 1;
                    let value = value
                        .strip_suffix('"')
                        .expect("token example must end in a quote");
                    assert_eq!(value, PLACEHOLDER, "{name}");
                    assert!(ws(Some(value), &[]).check_websocket_auth().is_err());
                }
            }
            assert!(count > 0, "{name} has no websocket_token example");
        }
    }

    #[test]
    fn check_websocket_auth_accepts_a_valid_token_and_origins() {
        let origins = [
            "http://localhost:3000",
            "https://dash.example.org",
            "http://127.0.0.1:8080",
            "http://[::1]:3000",
            "HTTP://LOCALHOST:3000",
            "http://localhost",
        ];
        assert_eq!(ws(Some(GOOD), &origins).check_websocket_auth(), Ok(()));
    }

    #[test]
    fn check_websocket_auth_rejects_malformed_origin_entries() {
        let cases = [
            ("*", "wildcards are not supported"),
            ("null", "never allowed"),
            ("localhost:3000", "write scheme://host[:port]"),
            ("http://localhost:3000/", "write \"http://localhost:3000\""),
            ("http://localhost:3000/app", "no path, query or fragment"),
            ("http://localhost:3000?x=1", "no path, query or fragment"),
            ("http://user@localhost:3000", "no user name"),
            ("http://localhost:80", "write \"http://localhost\""),
            ("https://example.org:443", "write \"https://example.org\""),
            ("ftp://example.org", "only http and https"),
            ("http://", "write scheme://host[:port]"),
            ("http://local host", "host may contain only"),
            ("http://localhost:0", "port"),
            ("http://localhost:65536", "port"),
            ("http://localhost:30x0", "port"),
            ("", "write scheme://host[:port]"),
        ];
        for (entry, fragment) in cases {
            let err = ws(Some(GOOD), &[entry]).check_websocket_auth().unwrap_err();
            let prefix = format!("[host] websocket_allowed_origins entry {entry:?}");
            assert!(err.starts_with(&prefix), "{entry:?}: {err}");
            assert!(err.contains(fragment), "{entry:?}: {err}");
        }
    }

    #[test]
    fn test_example_config_documents_websocket_auth_keys() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../coppad.toml.example");
        let text = std::fs::read_to_string(path).unwrap();

        // Both keys appear as commented `key = value` lines inside [host].
        let mut table = String::new();
        let mut token_line = false;
        let mut origins_line = false;
        for line in text.lines() {
            let trimmed = line.trim_start_matches('#').trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains(' ') {
                table = trimmed.to_string();
            }
            let commented = line.trim_start().starts_with('#');
            if commented && trimmed.starts_with("websocket_token = ") {
                assert_eq!(table, "[host]", "websocket_token outside [host]: {line:?}");
                token_line = true;
            }
            if commented && trimmed.starts_with("websocket_allowed_origins = ") {
                assert_eq!(
                    table, "[host]",
                    "websocket_allowed_origins outside [host]: {line:?}"
                );
                origins_line = true;
            }
        }
        assert!(token_line, "no commented websocket_token line in [host]");
        assert!(
            origins_line,
            "no commented websocket_allowed_origins line in [host]"
        );

        // COP-303: the WebSocket-only address is documented in [host] as an
        // opt-in, commented out, so the example keeps every listener on
        // bind_address.
        let mut table = String::new();
        let mut address_line = false;
        for line in text.lines() {
            let trimmed = line.trim_start_matches('#').trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains(' ') {
                table = trimmed.to_string();
            }
            if trimmed.starts_with("websocket_bind_address = ") {
                assert!(
                    line.trim_start().starts_with('#'),
                    "websocket_bind_address must stay commented out: {line:?}"
                );
                assert_eq!(
                    table, "[host]",
                    "websocket_bind_address outside [host]: {line:?}"
                );
                address_line = true;
            }
        }
        assert!(
            address_line,
            "no commented websocket_bind_address line in [host]"
        );

        // COP-176: the address-origin rule is documented in [host] as an
        // opt-in, commented out, so the example keeps it off.
        let mut table = String::new();
        let mut address_origin_line = false;
        for line in text.lines() {
            let trimmed = line.trim_start_matches('#').trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains(' ') {
                table = trimmed.to_string();
            }
            if trimmed.starts_with("websocket_allow_address_origin = ") {
                assert!(
                    line.trim_start().starts_with('#'),
                    "websocket_allow_address_origin must stay commented out: {line:?}"
                );
                assert_eq!(
                    table, "[host]",
                    "websocket_allow_address_origin outside [host]: {line:?}"
                );
                address_origin_line = true;
            }
        }
        assert!(
            address_origin_line,
            "no commented websocket_allow_address_origin line in [host]"
        );
        let example: DaemonConfig = toml::from_str(&text).unwrap();
        assert!(!example.host.websocket_allow_address_origin);
        assert_eq!(example.host.websocket_bind_address, None);
        assert_eq!(example.host.bind_address, "127.0.0.1");
        assert!(text.contains("openssl rand -hex 32"));

        let config: DaemonConfig = toml::from_str(&text).unwrap();
        assert!(!config.host.websocket_enabled);
    }

    #[test]
    fn example_config_documents_ptt_invert() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../coppad.toml.example");
        let text = std::fs::read_to_string(path).unwrap();

        // A real (uncommented) `ptt_invert = false` line inside [radio].
        let mut table = String::new();
        let mut invert_line = false;
        for line in text.lines() {
            let trimmed = line.trim_start_matches('#').trim();
            if trimmed.starts_with('[') && trimmed.ends_with(']') && !trimmed.contains(' ') {
                table = trimmed.to_string();
            }
            let commented = line.trim_start().starts_with('#');
            if !commented && trimmed.starts_with("ptt_invert = ") {
                assert_eq!(table, "[radio]", "ptt_invert outside [radio]: {line:?}");
                assert_eq!(trimmed, "ptt_invert = false");
                invert_line = true;
            }
        }
        assert!(invert_line, "no uncommented ptt_invert line in [radio]");
        assert!(text.contains("cm108:<hidraw-path>"));

        let config: DaemonConfig = toml::from_str(&text).unwrap();
        assert!(!config.radio.ptt_invert);
    }

    #[test]
    fn unix_candidates_are_cwd_then_home_config_then_etc() {
        assert_eq!(
            config_candidates(&unix_env(Some("/home/op"), None)),
            vec![
                PathBuf::from("coppad.toml"),
                Path::new("/home/op")
                    .join(".config")
                    .join("coppa")
                    .join("coppad.toml"),
                PathBuf::from("/etc/coppa/coppad.toml"),
            ]
        );
    }

    #[test]
    fn an_absolute_xdg_config_home_replaces_the_home_candidate() {
        assert_eq!(
            config_candidates(&unix_env(Some("/home/op"), Some("/srv/xdg"))),
            vec![
                PathBuf::from(CONFIG_FILE_NAME),
                user_candidate("/srv/xdg"),
                PathBuf::from(SYSTEM_CONFIG_PATH),
            ]
        );
    }

    #[test]
    fn a_relative_or_empty_xdg_config_home_falls_back_to_home() {
        let home_only = config_candidates(&unix_env(Some("/home/op"), None));
        for xdg in ["", "relative/xdg", "./xdg"] {
            assert_eq!(
                config_candidates(&unix_env(Some("/home/op"), Some(xdg))),
                home_only,
                "XDG_CONFIG_HOME={xdg:?}"
            );
        }
    }

    #[test]
    fn an_unset_empty_or_relative_home_has_no_user_candidate() {
        for home in [None, Some(""), Some("relative/home")] {
            assert_eq!(
                config_candidates(&unix_env(home, None)),
                vec![
                    PathBuf::from(CONFIG_FILE_NAME),
                    PathBuf::from(SYSTEM_CONFIG_PATH)
                ],
                "HOME={home:?}"
            );
        }
    }

    #[test]
    fn windows_candidates_are_cwd_then_appdata_and_ignore_home_and_xdg() {
        let appdata = "C:\\Users\\op\\AppData\\Roaming";
        let env = ConfigEnv {
            windows: true,
            home: Some(OsString::from("/home/op")),
            xdg_config_home: Some(OsString::from("/srv/xdg")),
            appdata: Some(OsString::from(appdata)),
        };
        assert_eq!(
            config_candidates(&env),
            vec![PathBuf::from(CONFIG_FILE_NAME), user_candidate(appdata)]
        );

        for appdata in [None, Some(OsString::new())] {
            let env = ConfigEnv {
                appdata,
                ..env.clone()
            };
            assert_eq!(
                config_candidates(&env),
                vec![PathBuf::from(CONFIG_FILE_NAME)],
                "{env:?}"
            );
        }
    }

    #[test]
    fn from_process_uses_this_platform() {
        assert_eq!(ConfigEnv::from_process().windows, cfg!(windows));
    }

    #[test]
    fn discover_uses_the_first_existing_candidate() {
        let dir = ScratchDir::new("first-wins");
        let missing = dir.0.join("missing.toml");
        let first = dir.write("a/coppad.toml", "[engine]\ncallsign = \"W5AU\"\n");
        let second = dir.write("b/coppad.toml", "[engine]\ncallsign = \"VK2ABC\"\n");
        let candidates = vec![missing, first.clone(), second];
        let found = DaemonConfig::discover(&candidates).unwrap();
        assert_eq!(found.source.as_ref(), Some(&first));
        assert_eq!(found.config.engine.callsign, "W5AU");
        assert_eq!(found.shared.callsign.as_deref(), Some("W5AU"));
        assert_eq!(found.shared.profile, None);
        assert_eq!(found.searched, candidates[..2]);
        assert!(found.permission_denied.is_empty());
    }

    #[test]
    fn discover_falls_back_to_defaults_when_nothing_exists() {
        let dir = ScratchDir::new("none");
        let candidates = vec![
            dir.0.join("coppad.toml"),
            dir.0.join("no/such/dir/coppad.toml"),
        ];
        let found = DaemonConfig::discover(&candidates).unwrap();
        assert_eq!(found.source, None);
        assert_eq!(found.searched, candidates);
        assert_eq!(found.config.engine.callsign, "");
        assert_eq!(found.shared, SharedSettings::default());
        assert_eq!(found.config.audio.sample_rate, 48_000);
        assert_eq!(
            found.search_summary(),
            format!("{}, {}", candidates[0].display(), candidates[1].display())
        );
    }

    #[test]
    fn discover_skips_a_candidate_under_a_regular_file() {
        let dir = ScratchDir::new("not-a-dir");
        let file = dir.write("plain", "");
        let valid = dir.write("valid/coppad.toml", "");
        let found = DaemonConfig::discover(&[file.join("coppad.toml"), valid.clone()]).unwrap();
        assert_eq!(found.source, Some(valid));
    }

    #[test]
    fn discover_fails_on_a_directory_naming_it() {
        let dir = ScratchDir::new("is-dir");
        let candidate = dir.0.join("coppad.toml");
        std::fs::create_dir(&candidate).unwrap();
        let valid = dir.write("valid/coppad.toml", "");
        let err = DaemonConfig::discover(&[candidate.clone(), valid])
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with(&format!("Failed to parse config {}", candidate.display())),
            "{err}"
        );
    }

    #[test]
    fn discover_fails_on_an_unknown_key_without_trying_the_next_file() {
        let dir = ScratchDir::new("typo");
        let broken = dir.write("a/coppad.toml", "[engine]\ncalsign = \"W5AU\"\n");
        let valid = dir.write("b/coppad.toml", "[engine]\ncallsign = \"W5AU\"\n");
        let err = DaemonConfig::discover(&[broken.clone(), valid])
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with(&format!("Failed to parse config {}", broken.display())),
            "{err}"
        );
        assert!(err.contains("unknown field `calsign`"), "{err}");
    }

    #[test]
    fn discover_fails_on_malformed_toml_naming_it() {
        let dir = ScratchDir::new("malformed");
        let broken = dir.write("coppad.toml", "this is not valid [[[toml");
        let err = DaemonConfig::discover(std::slice::from_ref(&broken))
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with(&format!("Failed to parse config {}", broken.display())),
            "{err}"
        );
    }

    #[test]
    fn shared_settings_preserve_presence_and_empty_values() {
        let defaults = SharedSettings::from_validated_toml("").unwrap();
        assert_eq!(defaults.profile, None);
        assert_eq!(DaemonConfig::default().engine.profile, "HF_STANDARD");
        let explicit = SharedSettings::from_validated_toml(
            "[engine]\nprofile = \"HF_STANDARD\"\ncallsign = \"\"\n[audio]\ninput_device = \"\"\noutput_device = \"\"\n[radio]\nband = \"\"\n"
        ).unwrap();
        assert_eq!(explicit.profile.as_deref(), Some("HF_STANDARD"));
        assert_eq!(explicit.callsign, None);
        assert_eq!(explicit.input_device, None);
        assert_eq!(explicit.output_device, None);
        assert_eq!(explicit.band.as_deref(), Some(""));
    }

    #[test]
    fn cop333_shared_view_reports_max_tx_duration_only_when_written() {
        assert_eq!(
            SharedSettings::from_validated_toml("")
                .unwrap()
                .max_tx_duration_s,
            None
        );
        for value in [90, 0, 3601] {
            let text = format!("[radio]\nmax_tx_duration_s = {value}\n");
            assert_eq!(
                SharedSettings::from_validated_toml(&text)
                    .unwrap()
                    .max_tx_duration_s,
                Some(value)
            );
        }
        assert_eq!(
            RadioConfig::default().max_tx_duration_s,
            DEFAULT_MAX_TX_DURATION_S
        );
    }

    #[test]
    fn shared_view_covers_every_cli_key_in_a_full_config() {
        let config = DaemonConfig::default();
        let text = toml::to_string(&config).unwrap();
        let shared = SharedSettings::from_validated_toml(&text).unwrap();
        assert!(shared.profile.is_some());
        assert!(shared.ptt_method.is_some());
        assert!(shared.rigctld_address.is_some());
        assert!(shared.ptt_pre_delay_ms.is_some());
        assert!(shared.ptt_tail_delay_ms.is_some());
        assert_eq!(shared.max_tx_duration_s, Some(DEFAULT_MAX_TX_DURATION_S));
        // Optional frequency and band are absent in the daemon default;
        // writing them makes the presence view report them too.
        let mut config = config;
        config.engine.callsign = "W5AU".into();
        config.audio.input_device = "in".into();
        config.audio.output_device = "out".into();
        config.radio.frequency_hz = Some(14_074_000);
        config.radio.band = Some("20m".into());
        let full = SharedSettings::from_validated_toml(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(full.callsign.as_deref(), Some("W5AU"));
        assert_eq!(full.input_device.as_deref(), Some("in"));
        assert_eq!(full.output_device.as_deref(), Some("out"));
        assert_eq!(full.frequency_hz, Some(14_074_000));
        assert_eq!(full.band.as_deref(), Some("20m"));
    }

    #[test]
    fn strict_config_rejects_typo_before_shared_view() {
        let path = std::env::temp_dir().join(format!("cop57_typo_{}.toml", std::process::id()));
        std::fs::write(&path, "[engine]\ncalsign = \"W5AU\"\n").unwrap();
        let error = DaemonConfig::load_with_shared(&path)
            .unwrap_err()
            .to_string();
        assert_eq!(error, DaemonConfig::load(&path).unwrap_err().to_string());
        std::fs::remove_file(path).unwrap();
        assert!(error.contains("unknown field `calsign`"), "{error}");
        assert!(error.contains("line 2, column 1"), "{error}");
    }

    #[test]
    fn search_summary_marks_permission_denied_candidates() {
        let found = Discovered {
            config: DaemonConfig::default(),
            shared: SharedSettings::default(),
            source: None,
            searched: vec![
                PathBuf::from("coppad.toml"),
                PathBuf::from("/home/op/.config/coppa/coppad.toml"),
                PathBuf::from("/etc/coppa/coppad.toml"),
            ],
            permission_denied: vec![PathBuf::from("/home/op/.config/coppa/coppad.toml")],
        };
        assert_eq!(
            found.search_summary(),
            "coppad.toml, /home/op/.config/coppa/coppad.toml (permission denied), \
             /etc/coppa/coppad.toml"
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_skips_a_dangling_symlink() {
        let dir = ScratchDir::new("dangling");
        let link = dir.0.join("coppad.toml");
        std::os::unix::fs::symlink(dir.0.join("nowhere.toml"), &link).unwrap();
        let valid = dir.write("valid/coppad.toml", "[engine]\ncallsign = \"W5AU\"\n");
        let found = DaemonConfig::discover(&[link, valid.clone()]).unwrap();
        assert_eq!(found.source, Some(valid));
        assert_eq!(found.config.engine.callsign, "W5AU");
    }

    /// Remove every permission from `dir`. Returns false when the process can
    /// still list it (it runs as root), so a permission test cannot run.
    #[cfg(unix)]
    fn lock(dir: &Path) -> bool {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read_dir(dir).is_ok() {
            eprintln!(
                "skipping: {} is still readable at mode 000 (root?)",
                dir.display()
            );
            return false;
        }
        true
    }

    #[cfg(unix)]
    #[test]
    fn discover_skips_and_records_a_candidate_under_an_unenterable_directory() {
        let dir = ScratchDir::new("locked-parent");
        let hidden = dir.write("home/.config/coppa/coppad.toml", "");
        let valid = dir.write("etc/coppad.toml", "[engine]\ncallsign = \"W5AU\"\n");
        if !lock(&dir.0.join("home/.config")) {
            return;
        }
        let candidates = vec![hidden.clone(), valid.clone()];
        let found = DaemonConfig::discover(&candidates).unwrap();
        assert_eq!(found.source, Some(valid));
        assert_eq!(found.config.engine.callsign, "W5AU");
        assert_eq!(found.searched, candidates);
        assert_eq!(found.permission_denied, vec![hidden.clone()]);
        assert!(
            found
                .search_summary()
                .starts_with(&format!("{} (permission denied), ", hidden.display())),
            "{}",
            found.search_summary()
        );
    }

    #[cfg(unix)]
    #[test]
    fn discover_fails_on_an_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = ScratchDir::new("locked-file");
        let unreadable = dir.write("a/coppad.toml", "");
        let valid = dir.write("b/coppad.toml", "");
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::read(&unreadable).is_ok() {
            eprintln!(
                "skipping: {} is still readable at mode 000 (root?)",
                unreadable.display()
            );
            return;
        }
        let err = DaemonConfig::discover(&[unreadable.clone(), valid])
            .unwrap_err()
            .to_string();
        assert!(
            err.starts_with(&format!("Failed to parse config {}", unreadable.display())),
            "{err}"
        );
        assert!(err.contains("ermission denied"), "{err}");
    }

    #[test]
    fn check_sample_rate_accepts_the_engine_rate() {
        assert_eq!(DaemonConfig::default().check_sample_rate(), Ok(()));
    }

    #[test]
    fn check_sample_rate_accepts_another_positive_hardware_rate() {
        let mut config = DaemonConfig::default();
        config.audio.sample_rate = 44_100;
        assert_eq!(config.check_sample_rate(), Ok(()));
        assert_eq!(
            coppa_engine::profiles::get_profile(&config.engine.profile)
                .unwrap()
                .sample_rate,
            48_000
        );
    }

    #[test]
    fn check_sample_rate_rejects_zero() {
        let mut config = DaemonConfig::default();
        config.audio.sample_rate = 0;
        assert!(config
            .check_sample_rate()
            .unwrap_err()
            .contains("sample_rate = 0"));
    }

    #[test]
    fn audio_ids_channels_roundtrip_and_conflicting_selectors_fail() {
        let config: DaemonConfig = toml::from_str(
            "[audio]\ninput_device_id = \"alsa:rx\"\noutput_device_id = \"alsa:tx\"\ninput_channel = 1\noutput_channel = 2\nsample_rate = 44100\n"
        ).unwrap();
        assert_eq!(config.audio.input_device_id, "alsa:rx");
        assert_eq!(config.audio.output_device_id, "alsa:tx");
        assert_eq!(config.audio.input_channel, 1);
        assert_eq!(config.audio.output_channel, 2);
        assert_eq!(config.check_audio_selectors(), Ok(()));
        let printed = toml::to_string(&config).unwrap();
        assert_eq!(
            toml::from_str::<DaemonConfig>(&printed)
                .unwrap()
                .audio
                .output_channel,
            2
        );

        let conflict: DaemonConfig =
            toml::from_str("[audio]\ninput_device = \"USB\"\ninput_device_id = \"alsa:rx\"\n")
                .unwrap();
        assert!(conflict
            .check_audio_selectors()
            .unwrap_err()
            .contains("input_device and input_device_id"));
        let conflict: DaemonConfig =
            toml::from_str("[audio]\noutput_device = \"USB\"\noutput_device_id = \"alsa:tx\"\n")
                .unwrap();
        assert!(conflict
            .check_audio_selectors()
            .unwrap_err()
            .contains("output_device and output_device_id"));
    }

    #[test]
    fn an_unknown_key_in_a_section_is_a_parse_error_naming_it() {
        let err = toml::from_str::<DaemonConfig>("[engine]\ncalsign = \"W5AU\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field `calsign`"), "{err}");
        assert!(err.contains("`callsign`"), "{err}");
    }

    #[test]
    fn an_unknown_table_or_top_level_key_is_a_parse_error_naming_it() {
        let err = toml::from_str::<DaemonConfig>("[radoi]\nptt_method = \"rigctld\"\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field `radoi`"), "{err}");
        assert!(err.contains("`radio`"), "{err}");

        let err = toml::from_str::<DaemonConfig>("top_level_extra = 1\n")
            .unwrap_err()
            .to_string();
        assert!(err.contains("unknown field `top_level_extra`"), "{err}");
    }

    #[test]
    fn every_section_rejects_unknown_keys() {
        for section in ["audio", "radio", "host", "engine", "station_id"] {
            let err = toml::from_str::<DaemonConfig>(&format!("[{section}]\nnot_a_key = 1\n"))
                .unwrap_err()
                .to_string();
            assert!(
                err.contains("unknown field `not_a_key`"),
                "[{section}]: {err}"
            );
        }
    }

    #[test]
    fn check_profile_accepts_every_built_in_name_case_insensitively() {
        let mut config = DaemonConfig::default();
        for name in coppa_engine::profiles::list_profiles() {
            config.engine.profile = (*name).to_string();
            assert_eq!(config.check_profile(), Ok(()), "{name}");
        }
        config.engine.profile = "hf_standard".into();
        assert_eq!(config.check_profile(), Ok(()));
    }

    #[test]
    fn check_profile_rejects_an_unknown_name_listing_the_valid_ones() {
        let mut config = DaemonConfig::default();
        config.engine.profile = "HF_STANDRD".into();
        let err = config.check_profile().unwrap_err();
        assert!(
            err.starts_with("[engine] profile = \"HF_STANDRD\" is not a known profile"),
            "{err}"
        );
        for name in [
            "HF_ROBUST",
            "HF_STANDARD",
            "VHF_FAST",
            "EMERGENCY",
            "HF_NARROW",
        ] {
            assert!(err.contains(name), "{name} missing: {err}");
        }
    }

    #[test]
    fn websocket_enabled_needs_a_websocket_build() {
        let mut config = DaemonConfig::default();
        assert!(config.check_websocket_built(false).is_ok());
        config.host.websocket_enabled = true;
        assert!(config.check_websocket_built(true).is_ok());
        let err = config.check_websocket_built(false).unwrap_err();
        assert!(err.contains("--features websocket"), "{err}");
        assert!(err.contains("websocket_enabled = false"), "{err}");
    }

    #[test]
    fn check_buffer_size_rejects_zero_and_accepts_the_default() {
        let mut config = DaemonConfig::default();
        assert_eq!(config.check_buffer_size(), Ok(()));
        config.audio.buffer_size = 0;
        let err = config.check_buffer_size().unwrap_err();
        assert!(
            err.starts_with("[audio] buffer_size = 0 is not supported"),
            "{err}"
        );
        assert!(err.contains("set buffer_size = 8192"), "{err}");
    }

    /// COP-85: `check_for_run` reports each gate with the text the
    /// individual check produces, as run mode did before it was gathered.
    #[test]
    fn check_for_run_reports_each_gate_with_its_startup_text() {
        let mut config = DaemonConfig::default();
        assert_eq!(config.check_for_run(), Ok(()));

        config.engine.profile = "HF_STANDRD".to_string();
        assert_eq!(config.check_for_run(), config.check_profile());
        assert!(config.check_for_run().is_err());

        let mut config = DaemonConfig::default();
        config.audio.buffer_size = 0;
        assert_eq!(config.check_for_run(), config.check_buffer_size());
        assert!(config.check_for_run().is_err());

        let mut config = DaemonConfig::default();
        config.radio.max_tx_duration_s = 0;
        assert_eq!(config.check_for_run(), config.check_radio_timing());
        assert!(config.check_for_run().is_err());

        let mut config = DaemonConfig::default();
        config.host.websocket_enabled = true;
        assert_eq!(config.check_for_run(), config.check_websocket_auth());
        assert!(config.check_for_run().is_err());
    }

    /// COP-85: the no-audio build refuses a named device with the text
    /// run mode always used, and an audio build accepts it.
    #[test]
    fn check_for_run_refuses_a_named_device_without_cpal_backend() {
        let mut config = DaemonConfig::default();
        assert_eq!(config.check_devices_built(false), Ok(()));
        config.audio.input_device = "x".to_string();
        assert_eq!(config.check_devices_built(true), Ok(()));
        assert_eq!(
            config.check_devices_built(false).unwrap_err(),
            "[audio] input_device = \"x\" is set, but this coppad was built without the \
             cpal-backend feature and opens no audio devices; rebuild with \
             --features cpal-backend, or clear [audio] input_device"
        );
        if !cfg!(feature = "cpal-backend") {
            assert_eq!(config.check_for_run(), config.check_devices_built(false));
        }
    }

    /// COP-85: a reload also refuses what `EventLoop::new` would refuse.
    #[test]
    fn check_for_reload_also_parses_ptt_method_and_frequency() {
        let config = DaemonConfig::default();
        assert_eq!(config.check_for_reload(), Ok(()));

        let mut config = DaemonConfig::default();
        config.radio.ptt_method = "bogus".to_string();
        assert_eq!(config.check_for_run(), Ok(()));
        let err = config.check_for_reload().unwrap_err();
        assert!(err.starts_with("invalid [radio] ptt_method: "), "{err}");

        let mut config = DaemonConfig::default();
        config.radio.band = Some("11m".to_string());
        assert_eq!(config.check_for_run(), Ok(()));
        assert_eq!(
            config.check_for_reload(),
            Err(config.radio.frequency_config().unwrap_err())
        );
    }

    fn toml_of(config: &DaemonConfig) -> String {
        toml::to_string(config).unwrap()
    }

    /// COP-85: a reload copies changed live keys and keeps restart-only ones.
    #[test]
    fn reload_plan_applies_live_keys_and_keeps_restart_only_keys() {
        let running = DaemonConfig::default();
        let mut file = DaemonConfig::default();
        file.radio.ptt_tail_delay_ms = 300;
        file.station_id.busy_hold_ms = 750;
        file.host.vara_command_port = 8310;
        file.engine.profile = "HF_ROBUST".to_string();

        let plan = plan_reload(&running, &file).unwrap();
        assert_eq!(
            plan.applied,
            ["[radio] ptt_tail_delay_ms", "[station_id] busy_hold_ms"]
        );
        assert_eq!(
            plan.restart_required,
            ["[engine] profile", "[host] vara_command_port"]
        );
        assert!(plan.applies("radio", "ptt_tail_delay_ms"));
        assert!(!plan.applies("host", "vara_command_port"));
        assert_eq!(plan.effective.radio.ptt_tail_delay_ms, 300);
        assert_eq!(plan.effective.station_id.busy_hold_ms, 750);
        assert_eq!(
            plan.effective.host.vara_command_port,
            running.host.vara_command_port
        );
        assert_eq!(plan.effective.engine.profile, running.engine.profile);
    }

    #[test]
    fn reload_plan_of_an_unchanged_file_changes_nothing() {
        let mut running = DaemonConfig::default();
        running.engine.callsign = "N0CALL".to_string();
        running.engine.grid = Some("FN20".to_string());
        let plan = plan_reload(&running, &running.clone()).unwrap();
        assert!(plan.applied.is_empty(), "{:?}", plan.applied);
        assert!(
            plan.restart_required.is_empty(),
            "{:?}",
            plan.restart_required
        );
        assert_eq!(toml_of(&plan.effective), toml_of(&running));
    }

    /// COP-85: an optional reloadable key that the file clears is cleared.
    #[test]
    fn reload_plan_clears_an_optional_live_key_the_file_drops() {
        let mut running = DaemonConfig::default();
        running.engine.grid = Some("FN20".to_string());
        let plan = plan_reload(&running, &DaemonConfig::default()).unwrap();
        assert_eq!(plan.applied, ["[engine] grid"]);
        assert_eq!(plan.effective.engine.grid, None);
    }

    /// COP-85: a renamed config field must not leave a dead reload entry.
    #[test]
    fn every_reloadable_key_names_a_real_config_key() {
        let mut config = DaemonConfig::default();
        config.engine.grid = Some("FN20".to_string());
        let toml::Value::Table(table) = toml::Value::try_from(&config).unwrap() else {
            panic!("config is not a table");
        };
        for (section, key) in RELOADABLE_KEYS {
            let section_table = table
                .get(*section)
                .and_then(toml::Value::as_table)
                .unwrap_or_else(|| panic!("no [{section}] section"));
            assert!(
                section_table.contains_key(*key),
                "[{section}] {key} is in RELOADABLE_KEYS but not in the config"
            );
        }
    }

    #[test]
    fn reload_plan_names_a_changed_token_without_its_value() {
        let secret = "s3cretTokenValue-0123456789abcdef";
        let running = DaemonConfig::default();
        let file: DaemonConfig =
            toml::from_str(&format!("[host]\nwebsocket_token = \"{secret}\"\n")).unwrap();
        let plan = plan_reload(&running, &file).unwrap();
        assert_eq!(plan.restart_required, ["[host] websocket_token"]);
        assert!(plan.applied.is_empty());
        for label in plan.applied.iter().chain(&plan.restart_required) {
            assert!(!label.contains(secret), "{label}");
        }
        assert!(plan.effective.host.websocket_token.is_none());
    }

    #[test]
    fn instance_names_are_letters_digits_and_inner_hyphens() {
        for name in ["hf", "vhf-2", "A1", &"a".repeat(32)] {
            assert_eq!(check_instance_name(name), Ok(()), "{name}");
        }
        for name in [
            "",
            "-hf",
            "hf-",
            "hf_1",
            "hf.1",
            "hf/1",
            "h\u{e9}",
            &"a".repeat(33),
        ] {
            assert_eq!(
                check_instance_name(name).unwrap_err(),
                "use 1 to 32 letters, digits and hyphens, not starting or ending with a hyphen",
                "{name:?}"
            );
        }
    }

    #[test]
    fn instance_config_candidates_use_coppad_name_toml() {
        assert_eq!(config_file_name(None), "coppad.toml");
        assert_eq!(config_file_name(Some("hf")), "coppad-hf.toml");
        let unix = ConfigEnv {
            windows: false,
            home: Some("/home/op".into()),
            xdg_config_home: None,
            appdata: None,
        };
        let windows = ConfigEnv {
            windows: true,
            home: None,
            xdg_config_home: None,
            appdata: Some("C:\\Users\\op\\AppData\\Roaming".into()),
        };
        for env in [&unix, &windows] {
            let named = config_candidates_named(env, &config_file_name(Some("hf")));
            assert!(!named.is_empty());
            for path in &named {
                assert!(path.ends_with("coppad-hf.toml"), "{}", path.display());
            }
            let plain = config_candidates(env);
            assert_eq!(plain.len(), named.len());
            for (plain, named) in plain.iter().zip(&named) {
                assert_eq!(plain.parent(), named.parent());
            }
        }
        assert_eq!(
            config_candidates(&unix),
            [
                PathBuf::from("coppad.toml"),
                PathBuf::from("/home/op/.config/coppa/coppad.toml"),
                PathBuf::from("/etc/coppa/coppad.toml"),
            ]
        );
        assert_eq!(
            config_candidates_named(&unix, "coppad-hf.toml").last(),
            Some(&PathBuf::from("/etc/coppa/coppad-hf.toml"))
        );
    }

    #[test]
    fn kiss_keys_default_off_on_port_8100() {
        let c = DaemonConfig::default();
        assert!(!c.host.kiss_enabled);
        assert_eq!(c.host.kiss_port, 8100);
    }

    #[test]
    fn check_kiss_built_gates_an_enabled_config() {
        let mut c = DaemonConfig::default();
        assert!(c.check_kiss_built(false).is_ok());
        c.host.kiss_enabled = true;
        assert!(c.check_kiss_built(true).is_ok());
        assert!(c
            .check_kiss_built(false)
            .unwrap_err()
            .contains("kiss-tnc feature"));
    }

    #[test]
    fn example_config_documents_the_kiss_keys() {
        let text = include_str!("../../../coppad.toml.example");
        let _: DaemonConfig = toml::from_str(text).unwrap();
        let host = text.split("[host]").nth(1).unwrap();
        assert!(host.contains("# kiss_enabled = true"));
        assert!(host.contains("# kiss_port = 8100"));
    }

    /// COP-278 (AC14): the example documents every `[recording]` key with
    /// its default, recording off, and still parses to the defaults.
    #[test]
    fn example_config_documents_the_recording_keys() {
        let text = include_str!("../../../coppad.toml.example");
        let parsed: DaemonConfig = toml::from_str(text).unwrap();
        assert_eq!(parsed.recording, RecordingConfig::default());
        let section = text.split("\n[recording]").nth(1).unwrap();
        let section = section.split("\n[").next().unwrap();
        for line in [
            "enabled = false",
            "directory = \"\"",
            "max_total_mb = 1000",
            "max_file_minutes = 10",
        ] {
            assert!(
                section.lines().any(|l| l.trim() == line),
                "[recording] in coppad.toml.example lacks {line:?}"
            );
        }
    }

    /// COP-278 (AC14): `[recording]` is off by default, parses, and rejects
    /// an unknown key by name.
    #[test]
    fn recording_section_defaults_off() {
        let recording = DaemonConfig::default().recording;
        assert_eq!(
            recording,
            RecordingConfig {
                enabled: false,
                directory: String::new(),
                max_total_mb: 1000,
                max_file_minutes: 10,
            }
        );
        let config: DaemonConfig =
            toml::from_str("[recording]\nenabled = true\ndirectory = \"/r\"").unwrap();
        assert!(config.recording.enabled);
        assert_eq!(config.recording.directory, "/r");
        assert_eq!(config.recording.max_total_mb, 1000);
        assert_eq!(config.recording.max_file_minutes, 10);
        let error = toml::from_str::<DaemonConfig>("[recording]\nmax_total_gb = 1")
            .unwrap_err()
            .to_string();
        assert!(error.contains("max_total_gb"), "{error}");
    }

    /// COP-278 (AC14): run mode refuses a bad `[recording]` section, naming
    /// the key.
    #[test]
    fn check_recording_names_the_key() {
        let with = |edit: &dyn Fn(&mut RecordingConfig)| {
            let mut config = DaemonConfig::default();
            edit(&mut config.recording);
            config
        };
        type Edit<'a> = &'a dyn Fn(&mut RecordingConfig);
        let cases: [(Edit, &str); 5] = [
            (
                &|r| {
                    r.enabled = true;
                    r.directory = String::new();
                },
                "[recording] directory",
            ),
            (
                &|r| {
                    r.enabled = true;
                    r.directory = "rel/dir".to_string();
                },
                "[recording] directory",
            ),
            (&|r| r.max_total_mb = 0, "[recording] max_total_mb"),
            (&|r| r.max_file_minutes = 0, "[recording] max_file_minutes"),
            (&|r| r.max_file_minutes = 61, "[recording] max_file_minutes"),
        ];
        for (edit, key) in cases {
            let config = with(edit);
            let error = config.check_for_run().unwrap_err();
            assert!(error.contains(key), "{error} should name {key}");
            assert_eq!(config.check_recording().unwrap_err(), error);
        }
        assert_eq!(
            with(&|r| r.max_file_minutes = 61).check_recording(),
            Err("[recording] max_file_minutes = 61 is outside 1-60".to_string())
        );
        assert_eq!(
            with(&|r| r.max_total_mb = 0).check_recording(),
            Err("[recording] max_total_mb = 0 is not supported; set at least 1".to_string())
        );
        assert_eq!(
            with(&|r| r.enabled = true).check_recording(),
            Err(
                "[recording] enabled = true needs [recording] directory set to an absolute path"
                    .to_string()
            )
        );
        assert!(DaemonConfig::default().check_for_run().is_ok());
        let absolute = std::env::temp_dir().join("coppa-recordings");
        let enabled = with(&|r| {
            r.enabled = true;
            r.directory = absolute.to_string_lossy().into_owned();
            r.max_file_minutes = 60;
            r.max_total_mb = 1;
        });
        assert_eq!(enabled.check_for_run(), Ok(()));
    }

    /// COP-278 (AC14): a reload keeps the running `[recording]` values and
    /// lists the changed keys as restart-only.
    #[test]
    fn reload_treats_recording_keys_as_restart_only() {
        let running = DaemonConfig::default();
        let mut file = DaemonConfig::default();
        file.recording.enabled = true;
        file.recording.max_total_mb = 50;
        let plan = plan_reload(&running, &file).unwrap();
        assert!(plan.applied.is_empty(), "{:?}", plan.applied);
        assert_eq!(
            plan.restart_required,
            ["[recording] enabled", "[recording] max_total_mb"]
        );
        assert_eq!(plan.effective.recording, running.recording);
    }

    /// COP-270 (AC6): `[host] listen_on_start` is restart-only, so a reload
    /// never overrides a host's live listening choice.
    #[test]
    fn reload_treats_listen_on_start_as_restart_only() {
        let running = DaemonConfig::default();
        let mut file = DaemonConfig::default();
        file.host.listen_on_start = true;
        let plan = plan_reload(&running, &file).unwrap();
        assert!(plan.applied.is_empty(), "{:?}", plan.applied);
        assert_eq!(plan.restart_required, ["[host] listen_on_start"]);
        assert!(!plan.effective.host.listen_on_start);
        assert!(!RELOADABLE_KEYS.contains(&("host", "listen_on_start")));
    }

    /// COP-270 (AC5): listening stays off by default, and the key parses.
    #[test]
    fn listen_on_start_defaults_off() {
        assert!(!HostConfig::default().listen_on_start);
        assert!(!DaemonConfig::default().host.listen_on_start);
        let config: DaemonConfig = toml::from_str("[host]\nlisten_on_start = true").unwrap();
        assert!(config.host.listen_on_start);
    }

    /// COP-270 (AC7): the example sets `listen_on_start = false` in `[host]`
    /// and says it needs a restart.
    #[test]
    fn example_config_documents_listen_on_start() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../coppad.toml.example");
        // A core.autocrlf=true checkout (the Windows CI runner) has CRLF line
        // endings; the `\n` patterns below expect LF.
        let text = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let config: DaemonConfig = toml::from_str(&text).unwrap();
        assert!(!config.host.listen_on_start);
        let host = text
            .split("\n[host]\n")
            .nth(1)
            .and_then(|rest| rest.split("\n[").next())
            .expect("coppad.toml.example has a [host] table");
        let at = host
            .find("\nlisten_on_start = false\n")
            .expect("[host] sets listen_on_start = false");
        let comment: String = host[..at]
            .lines()
            .rev()
            .take_while(|line| line.starts_with('#'))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            comment.to_lowercase().contains("restart"),
            "the comment above listen_on_start must say it needs a restart: {comment}"
        );
    }
}

#[cfg(test)]
mod fade_protection_tests {
    use super::*;
    #[test]
    fn fade_protection_config_modes() {
        assert_eq!(
            SessionConfig::default().fade_protection,
            FadeProtection::Accept
        );
        for (value, mode) in [
            ("off", FadeProtection::Off),
            ("accept", FadeProtection::Accept),
            ("request", FadeProtection::Request),
        ] {
            let config: DaemonConfig =
                toml::from_str(&format!("[session]\nfade_protection = \"{}\"", value)).unwrap();
            assert_eq!(config.session.fade_protection, mode);
        }
        let error = toml::from_str::<DaemonConfig>("[session]\nfade_protection = \"yes\"")
            .unwrap_err()
            .to_string();
        assert!(error.contains("fade_protection"), "{error}");
        toml::from_str::<DaemonConfig>(include_str!("../../../coppad.toml.example")).unwrap();
    }
}

#[cfg(test)]
mod cop305_adaptive_speed_level_tests {
    use super::*;

    #[test]
    fn cop305_adaptive_speed_level_parses_and_defaults() {
        assert!(!SessionConfig::default().adaptive_speed_level);
        assert!(!DaemonConfig::default().session.adaptive_speed_level);
        let on: DaemonConfig = toml::from_str("[session]\nadaptive_speed_level = true").unwrap();
        assert!(on.session.adaptive_speed_level);
        let off: DaemonConfig = toml::from_str("[session]\nadaptive_speed_level = false").unwrap();
        assert!(!off.session.adaptive_speed_level);
        let error = toml::from_str::<DaemonConfig>("[session]\nadaptive_speed_level = \"yes\"")
            .unwrap_err()
            .to_string();
        assert!(error.contains("expected a boolean"), "{error}");
        let printed = toml::to_string_pretty(&DaemonConfig::default()).unwrap();
        assert!(
            printed.contains("adaptive_speed_level = false"),
            "--print-default-config must list the key: {printed}"
        );
        let example: DaemonConfig =
            toml::from_str(include_str!("../../../coppad.toml.example")).unwrap();
        assert_eq!(
            example.session.adaptive_speed_level,
            SessionConfig::default().adaptive_speed_level,
            "coppad.toml.example must show the shipped default"
        );
    }

    #[test]
    fn cop305_adaptive_speed_level_is_restart_only() {
        assert!(!RELOADABLE_KEYS.contains(&("session", "adaptive_speed_level")));
    }
}

#[cfg(test)]
mod cop279_narrow_tests {
    use super::*;
    #[test]
    fn check_profile_accepts_hf_narrow() {
        let mut c = DaemonConfig::default();
        c.engine.profile = "hf_narrow".into();
        assert_eq!(c.check_profile(), Ok(()));
    }

    #[test]
    fn cop279_profile_airtime_gate_refuses_an_overlong_level_1_key_up() {
        let mut c = DaemonConfig::default();
        c.engine.profile = "HF_NARROW".into();
        c.radio.ptt_pre_delay_ms = 3000;
        c.radio.max_tx_duration_s = 10;
        assert_eq!(c.check_profile_airtime().unwrap_err(), "[engine] profile = \"HF_NARROW\": its shortest speed level 1 frame keys the transmitter for 10.13 s (3.00 s PTT pre-delay, 6.93 s frame, 0.20 s PTT tail), more than [radio] max_tx_duration_s = 10. Station ID goes at level 1, so raise max_tx_duration_s to at least 11 or shorten the PTT delays");
    }
    #[test]
    fn cop279_profile_airtime_gate_passes_every_profile_at_defaults() {
        for name in coppa_engine::profiles::list_profiles() {
            let mut c = DaemonConfig::default();
            c.engine.profile = (*name).into();
            assert!(c.check_profile_airtime().is_ok(), "{name}");
            if *name == "HF_NARROW" {
                c.radio.max_tx_duration_s = 10;
                assert!(c.check_profile_airtime().is_ok());
            }
        }
    }
}

#[cfg(test)]
mod cop282_tci_tests {
    use super::*;

    #[test]
    fn audio_backend_defaults_to_cpal_and_parses_tci() {
        assert_eq!(AudioConfig::default().backend, AudioBackend::Cpal);
        let tci: DaemonConfig = toml::from_str("[audio]\nbackend = 'tci'").unwrap();
        assert_eq!(tci.audio.backend, AudioBackend::Tci);
        assert!(toml::from_str::<DaemonConfig>("[audio]\nbackend = 'bogus'").is_err());
    }

    #[test]
    fn ptt_method_tci_parses_and_the_unknown_method_error_lists_it() {
        assert_eq!(PttConfig::parse("tci").unwrap(), PttConfig::Tci);
        assert_eq!(PttConfig::parse("TCI").unwrap(), PttConfig::Tci);
        assert!(PttConfig::parse("bogus")
            .unwrap_err()
            .to_string()
            .contains("\"tci\""));
    }

    #[test]
    fn tci_address_accepts_host_port_and_ws_urls_and_refuses_wss() {
        let mut c = RadioConfig {
            tci_address: Some("127.0.0.1:40001".into()),
            ..Default::default()
        };
        assert_eq!(c.tci_url().unwrap(), "ws://127.0.0.1:40001");
        c.tci_address = Some("ws://radio.local:40001".into());
        assert_eq!(c.tci_url().unwrap(), "ws://radio.local:40001");
        c.tci_address = Some("wss://radio:40001".into());
        assert!(c.tci_url().unwrap_err().contains("uses TLS"));
        c.tci_address = Some("radio".into());
        assert!(c.tci_url().unwrap_err().contains("not host:port"));
    }

    fn tci_config() -> DaemonConfig {
        let mut c = DaemonConfig::default();
        c.audio.backend = AudioBackend::Tci;
        c.radio.ptt_method = "tci".into();
        c.radio.tci_address = Some("127.0.0.1:40001".into());
        c
    }

    #[test]
    fn configs_without_tci_pass_every_tci_gate() {
        let plain = DaemonConfig::default();
        assert!(!plain.uses_tci());
        assert_eq!(plain.check_tci(false), Ok(()));
        assert_eq!(plain.check_tci(true), Ok(()));
        assert!(tci_config().uses_tci());
        assert_eq!(tci_config().check_tci(true), Ok(()));
    }

    #[test]
    fn check_tci_refuses_tci_settings_in_a_build_without_the_feature() {
        assert_eq!(
            tci_config().check_tci(false).unwrap_err(),
            "[audio] backend = \"tci\" is set, but this coppad was built without the tci feature; rebuild with --features tci, or set backend = \"cpal\""
        );
        let mut ptt_only = DaemonConfig::default();
        ptt_only.radio.ptt_method = "tci".into();
        ptt_only.radio.tci_address = Some("127.0.0.1:40001".into());
        assert_eq!(
            ptt_only.check_tci(false).unwrap_err(),
            "[radio] ptt_method = \"tci\" is set, but this coppad was built without the tci feature; rebuild with --features tci, or choose another ptt_method"
        );
        assert_eq!(ptt_only.check_tci(true), Ok(()));
    }

    #[test]
    fn check_tci_needs_an_address() {
        let mut c = tci_config();
        c.radio.tci_address = None;
        let expected = "[radio] tci_address must be set when [audio] backend or [radio] ptt_method is \"tci\": the address of the SDR program's TCI server, for example \"127.0.0.1:40001\"";
        assert_eq!(c.check_tci(true).unwrap_err(), expected);
        c.radio.tci_address = Some(String::new());
        assert_eq!(c.check_tci(true).unwrap_err(), expected);
        c.radio.tci_address = Some("wss://radio:40001".into());
        assert_eq!(
            c.check_tci(true).unwrap_err(),
            "[radio] tci_address = \"wss://radio:40001\" uses TLS, which coppad's TCI client does not support; use ws://host:port or host:port"
        );
        c.radio.tci_address = Some("radio".into());
        assert_eq!(
            c.check_tci(true).unwrap_err(),
            "[radio] tci_address = \"radio\" is not host:port or a ws:// URL"
        );
    }

    #[test]
    fn check_tci_needs_tci_ptt_for_tci_audio() {
        let mut c = tci_config();
        c.radio.ptt_method = "rigctld".into();
        assert_eq!(
            c.check_tci(true).unwrap_err(),
            "[audio] backend = \"tci\" needs [radio] ptt_method = \"tci\": the radio transmits TCI audio only when coppad keys it over TCI"
        );
    }

    #[test]
    fn check_tci_refuses_sound_card_selectors_with_tci_audio() {
        for key in [
            "input_device",
            "output_device",
            "input_device_id",
            "output_device_id",
        ] {
            let mut c = tci_config();
            let field = match key {
                "input_device" => &mut c.audio.input_device,
                "output_device" => &mut c.audio.output_device,
                "input_device_id" => &mut c.audio.input_device_id,
                _ => &mut c.audio.output_device_id,
            };
            *field = "USB Audio".into();
            assert_eq!(
                c.check_tci(true).unwrap_err(),
                format!("[audio] {key} = \"USB Audio\" is a sound-card setting, but [audio] backend = \"tci\"; clear it or set backend = \"cpal\"")
            );
        }
        // ptt_method = "tci" with a sound card is allowed.
        let mut cpal_audio = tci_config();
        cpal_audio.audio.backend = AudioBackend::Cpal;
        cpal_audio.audio.input_device = "USB Audio".into();
        assert_eq!(cpal_audio.check_tci(true), Ok(()));
    }

    #[test]
    fn tci_keys_are_restart_only() {
        assert!(!RELOADABLE_KEYS.contains(&("audio", "backend")));
        assert!(!RELOADABLE_KEYS.contains(&("radio", "tci_address")));
    }
}
