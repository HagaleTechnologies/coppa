//! Presence-aware settings for the CLI's four modem commands.
use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use coppa_daemon::config::{
    check_ptt_timing, config_candidates, ConfigEnv, DaemonConfig, PttConfig, PttTimingError,
    SharedSettings, DEFAULT_MAX_TX_DURATION_S, MAX_MAX_TX_DURATION_S, MIN_MAX_TX_DURATION_S,
};
use std::time::Duration;

use crate::RigArgs;

const DEFAULT_PTT: &str = "none";
const DEFAULT_RIGCTLD: &str = "127.0.0.1:4532";
const DEFAULT_PTT_LEAD_MS: u64 = 50;
const DEFAULT_PTT_TAIL_MS: u64 = 200;
/// COP-334: the largest PTT lead or tail, in milliseconds, that `coppa tx`
/// and `coppa tune` accept. They hold PTT with no audio for the whole lead
/// and the whole tail, so a typo like 45000 would key a silent carrier for
/// minutes. 5000 ms matches the CLI's 5 s playback stall timeout. coppad
/// keeps its own rule against `max_tx_duration_s` (COP-321).
pub const MAX_PTT_DELAY_MS: u64 = 5000;

pub const ENV_VARS: [&str; 10] = [
    "COPPA_CONFIG",
    "COPPA_CALLSIGN",
    "COPPA_PROFILE",
    "COPPA_DEVICE",
    "COPPA_PTT",
    "COPPA_RIGCTLD",
    "COPPA_PTT_LEAD_MS",
    "COPPA_PTT_TAIL_MS",
    "COPPA_FREQUENCY_HZ",
    "COPPA_BAND",
];

pub const SETTINGS_HELP: &str =
    "Settings: a flag beats its COPPA_* variable, which beats coppad.toml, which beats the default.
The first config file found is ./coppad.toml, then $XDG_CONFIG_HOME/coppa/ or ~/.config/coppa/,
then /etc/coppa/ (Windows: .\\coppad.toml, then %APPDATA%\\coppa\\).
  --callsign      COPPA_CALLSIGN      [engine] callsign
  --profile       COPPA_PROFILE       [engine] profile
  --device        COPPA_DEVICE        [audio] output_device (tx, tune) / input_device (rx)
  --ptt           COPPA_PTT           [radio] ptt_method (none, vox or rigctld)
  --rigctld       COPPA_RIGCTLD       [radio] rigctld_address
  --ptt-lead-ms   COPPA_PTT_LEAD_MS   [radio] ptt_pre_delay_ms (0-5000)
  --ptt-tail-ms   COPPA_PTT_TAIL_MS   [radio] ptt_tail_delay_ms (0-5000)
  --frequency-hz  COPPA_FREQUENCY_HZ  [radio] frequency_hz
  --band          COPPA_BAND          [radio] band
  --config        COPPA_CONFIG        (the file itself)
[radio] max_tx_duration_s (1-3600, default 30) has no flag or variable. tx and tune refuse to
key PTT for longer than it, and release PTT if a transmission runs past it.
--verbose shows each value and where it came from.";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Flag(&'static str),
    Env(&'static str),
    File { key: &'static str, path: PathBuf },
    Default,
}
impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Flag(name) => write!(f, "--{name}"),
            Self::Env(name) => write!(f, "{name}"),
            Self::File { key, path } => write!(f, "{key} in {}", path.display()),
            Self::Default => write!(f, "default"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Setting<T> {
    pub value: T,
    pub source: Source,
}
impl<T> Setting<T> {
    fn new(value: T, source: Source) -> Self {
        Self { value, source }
    }
}

#[derive(Debug, Clone, Default)]
pub struct CliEnv(HashMap<&'static str, OsString>);
impl CliEnv {
    pub fn from_process() -> Self {
        Self(
            ENV_VARS
                .into_iter()
                .filter_map(|name| std::env::var_os(name).map(|v| (name, v)))
                .collect(),
        )
    }
    #[cfg(test)]
    pub fn from_pairs(pairs: impl IntoIterator<Item = (&'static str, OsString)>) -> Self {
        Self(pairs.into_iter().collect())
    }
    fn get(&self, name: &'static str) -> Result<Option<String>> {
        match self.0.get(name) {
            None => Ok(None),
            Some(value) if value.is_empty() => Ok(None),
            Some(value) => value
                .clone()
                .into_string()
                .map(Some)
                .map_err(|_| anyhow::anyhow!("{name} is not valid UTF-8")),
        }
    }
    fn number(&self, name: &'static str) -> Result<Option<u64>> {
        self.get(name)?
            .map(|value| {
                value.parse::<u64>().map_err(|_| {
                    anyhow::anyhow!("{name}={value:?} is not a whole number of milliseconds")
                })
            })
            .transpose()
    }
    fn frequency(&self) -> Result<Option<u64>> {
        self.get("COPPA_FREQUENCY_HZ")?
            .map(|value| {
                value.parse::<u64>().map_err(|_| {
                    anyhow::anyhow!("COPPA_FREQUENCY_HZ={value:?} is not a whole number of hertz")
                })
            })
            .transpose()
    }
}

#[derive(Debug, Clone, Copy)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Clone, Copy)]
enum FileSelection {
    Flag,
    Env,
    Search,
}

pub struct Layers {
    env: CliEnv,
    selection: FileSelection,
    pub shared: SharedSettings,
    pub path: Option<PathBuf>,
    searched: String,
}
impl Layers {
    pub fn load(config_flag: Option<&Path>, env: CliEnv) -> Result<Self> {
        let (explicit, selection) = match config_flag {
            Some(path) => (Some(path.to_path_buf()), FileSelection::Flag),
            None => match env.get("COPPA_CONFIG")? {
                Some(path) => (Some(PathBuf::from(path)), FileSelection::Env),
                None => (None, FileSelection::Search),
            },
        };
        if let Some(path) = explicit {
            let (_, shared) = DaemonConfig::load_with_shared(&path)
                .with_context(|| format!("Failed to load config {}", path.display()))?;
            return Ok(Self {
                env,
                selection,
                shared,
                path: Some(path),
                searched: String::new(),
            });
        }
        let found = DaemonConfig::discover(&config_candidates(&ConfigEnv::from_process()))?;
        let searched = found.search_summary();
        Ok(Self {
            env,
            selection,
            shared: found.shared,
            path: found.source,
            searched,
        })
    }
    #[cfg(test)]
    fn for_test(env: CliEnv, shared: SharedSettings) -> Self {
        Self {
            env,
            selection: FileSelection::Flag,
            shared,
            path: Some(PathBuf::from("station.toml")),
            searched: String::new(),
        }
    }
    fn file_source(&self, key: &'static str) -> Source {
        Source::File {
            key,
            path: self.path.clone().expect("file key has a source"),
        }
    }
    fn string(
        &self,
        flag: Option<&str>,
        flag_name: &'static str,
        env_name: &'static str,
        file: Option<&str>,
        file_key: &'static str,
    ) -> Result<Option<Setting<String>>> {
        if let Some(value) = flag {
            return Ok(Some(Setting::new(value.into(), Source::Flag(flag_name))));
        }
        if let Some(value) = self.env.get(env_name)? {
            return Ok(Some(Setting::new(value, Source::Env(env_name))));
        }
        Ok(file.map(|value| Setting::new(value.into(), self.file_source(file_key))))
    }
    fn number(
        &self,
        flag: Option<u64>,
        flag_name: &'static str,
        env_name: &'static str,
        file: Option<u64>,
        file_key: &'static str,
        default: u64,
    ) -> Result<Setting<u64>> {
        if let Some(value) = flag {
            return Ok(Setting::new(value, Source::Flag(flag_name)));
        }
        if let Some(value) = self.env.number(env_name)? {
            return Ok(Setting::new(value, Source::Env(env_name)));
        }
        if let Some(value) = file {
            return Ok(Setting::new(value, self.file_source(file_key)));
        }
        Ok(Setting::new(default, Source::Default))
    }
    pub fn profile(&self, flag: Option<&str>) -> Result<Option<Setting<String>>> {
        let result = self.string(
            flag,
            "profile",
            "COPPA_PROFILE",
            self.shared.profile.as_deref(),
            "[engine] profile",
        )?;
        if let Some(ref setting) = result {
            if coppa_engine::profiles::get_profile(&setting.value).is_none() {
                let suffix = if matches!(setting.source, Source::Flag(_)) {
                    String::new()
                } else {
                    format!(" (from {})", setting.source)
                };
                anyhow::bail!(
                    "Unknown profile: {}{}. Available: {}",
                    setting.value,
                    suffix,
                    coppa_engine::profiles::list_profiles().join(", ")
                );
            }
        }
        Ok(result)
    }
    pub fn callsign(&self, flag: Option<&str>) -> Result<Option<Setting<String>>> {
        self.string(
            flag,
            "callsign",
            "COPPA_CALLSIGN",
            self.shared.callsign.as_deref(),
            "[engine] callsign",
        )
    }
    pub fn device(
        &self,
        flag: Option<&str>,
        direction: Direction,
    ) -> Result<Option<Setting<String>>> {
        let (file, key) = match direction {
            Direction::Input => (self.shared.input_device.as_deref(), "[audio] input_device"),
            Direction::Output => (
                self.shared.output_device.as_deref(),
                "[audio] output_device",
            ),
        };
        self.string(flag, "device", "COPPA_DEVICE", file, key)
    }
    pub fn rig(&self, flags: &RigArgs) -> Result<RigSettings> {
        // COP-64: an explicit --device-id is a flag, so it beats a file or
        // environment device name.
        let device = if flags.device_id.is_some() {
            None
        } else {
            self.device(flags.device.as_deref(), Direction::Output)?
        };
        let ptt = self
            .string(
                flags.ptt.as_deref(),
                "ptt",
                "COPPA_PTT",
                self.shared.ptt_method.as_deref(),
                "[radio] ptt_method",
            )?
            .unwrap_or_else(|| Setting::new(DEFAULT_PTT.into(), Source::Default));
        let rigctld = self
            .string(
                flags.rigctld.as_deref(),
                "rigctld",
                "COPPA_RIGCTLD",
                self.shared.rigctld_address.as_deref(),
                "[radio] rigctld_address",
            )?
            .unwrap_or_else(|| Setting::new(DEFAULT_RIGCTLD.into(), Source::Default));
        let lead = self.number(
            flags.ptt_lead_ms,
            "ptt-lead-ms",
            "COPPA_PTT_LEAD_MS",
            self.shared.ptt_pre_delay_ms,
            "[radio] ptt_pre_delay_ms",
            DEFAULT_PTT_LEAD_MS,
        )?;
        let tail = self.number(
            flags.ptt_tail_ms,
            "ptt-tail-ms",
            "COPPA_PTT_TAIL_MS",
            self.shared.ptt_tail_delay_ms,
            "[radio] ptt_tail_delay_ms",
            DEFAULT_PTT_TAIL_MS,
        )?;
        // The station limit is file-only, shared with coppad.
        let max_tx = self
            .shared
            .max_tx_duration_s
            .map(|v| Setting::new(v, self.file_source("[radio] max_tx_duration_s")))
            .unwrap_or_else(|| Setting::new(DEFAULT_MAX_TX_DURATION_S, Source::Default));
        let (frequency_hz, band) = if flags.frequency_hz.is_some() || flags.band.is_some() {
            (
                flags
                    .frequency_hz
                    .map(|v| Setting::new(v, Source::Flag("frequency-hz"))),
                flags
                    .band
                    .as_ref()
                    .map(|v| Setting::new(v.clone(), Source::Flag("band"))),
            )
        } else {
            let env_freq = self.env.frequency()?;
            let env_band = self.env.get("COPPA_BAND")?;
            if env_freq.is_some() || env_band.is_some() {
                (
                    env_freq.map(|v| Setting::new(v, Source::Env("COPPA_FREQUENCY_HZ"))),
                    env_band.map(|v| Setting::new(v, Source::Env("COPPA_BAND"))),
                )
            } else {
                (
                    self.shared
                        .frequency_hz
                        .map(|v| Setting::new(v, self.file_source("[radio] frequency_hz"))),
                    self.shared
                        .band
                        .as_ref()
                        .map(|v| Setting::new(v.clone(), self.file_source("[radio] band"))),
                )
            }
        };
        Ok(RigSettings {
            device,
            device_id: flags.device_id.clone(),
            output_channel: flags.output_channel,
            ptt,
            rigctld,
            lead,
            tail,
            max_tx,
            frequency_hz,
            band,
        })
    }
    pub fn print_verbose_source(&self) {
        match (self.selection, &self.path) {
            (FileSelection::Flag | FileSelection::Env, Some(path))
            | (FileSelection::Search, Some(path)) => {
                eprintln!("[verbose] Configuration file: {}", path.display())
            }
            (FileSelection::Search, None) => eprintln!(
                "[verbose] Configuration file: none found (searched: {})",
                self.searched
            ),
            (FileSelection::Flag | FileSelection::Env, None) => {
                unreachable!("explicit path was loaded")
            }
        }
    }
}

pub struct RigSettings {
    pub device: Option<Setting<String>>,
    /// COP-64: `--device-id`, flag only. When set it replaces `device`.
    pub device_id: Option<String>,
    /// COP-64: `--output-channel`, flag only (zero-based).
    #[cfg_attr(not(feature = "cpal-backend"), allow(dead_code))]
    pub output_channel: u16,
    pub ptt: Setting<String>,
    pub rigctld: Setting<String>,
    pub lead: Setting<u64>,
    pub tail: Setting<u64>,
    /// COP-333: `[radio] max_tx_duration_s`, from the file or default only.
    pub max_tx: Setting<u64>,
    pub frequency_hz: Option<Setting<u64>>,
    pub band: Option<Setting<String>>,
}
impl RigSettings {
    /// Validate the entire live key-down before building PTT.
    pub fn key_down(&self, audio: Duration) -> Result<KeyDown> {
        let (lead, tail) = self.ptt_delays()?;
        let max_s = self.max_tx.value;
        match check_ptt_timing(max_s, self.lead.value, self.tail.value) {
            Err(PttTimingError::LimitOutOfRange) => anyhow::bail!(
                "max TX duration of {max_s} s from {} is outside {MIN_MAX_TX_DURATION_S}-{MAX_MAX_TX_DURATION_S} s, the range coppad accepts",
                self.max_tx.source
            ),
            Err(PttTimingError::DelaysFillLimit { delays_ms, .. }) => anyhow::bail!(
                "PTT lead {} ms ({}) + tail {} ms ({}) = {delays_ms} ms must be less than the {max_s} s max TX duration ({}): coppa would hold PTT with no audio for the whole limit",
                self.lead.value, self.lead.source, self.tail.value, self.tail.source, self.max_tx.source
            ),
            Ok(()) => {}
        }
        let max = Duration::from_secs(max_s);
        let total = lead + audio + tail;
        if total > max {
            anyhow::bail!(
                "coppa would key PTT for {:.2} s ({:.2} s lead + {:.2} s audio + {:.2} s tail), more than the {max_s} s max TX duration ({}): raise [radio] max_tx_duration_s or shorten the transmission",
                total.as_secs_f64(), lead.as_secs_f64(), audio.as_secs_f64(), tail.as_secs_f64(), self.max_tx.source
            );
        }
        Ok(KeyDown { lead, tail, max })
    }
    pub fn ptt_method(&self) -> Result<&'static str> {
        if matches!(self.ptt.source, Source::Flag(_)) {
            crate::validate_ptt_method(&self.ptt.value)?;
            return Ok(match self.ptt.value.as_str() {
                "none" => "none",
                "vox" => "vox",
                _ => "rigctld",
            });
        }
        match PttConfig::parse(&self.ptt.value) {
            Ok(PttConfig::None) => Ok("none"),
            Ok(PttConfig::Vox) => Ok("vox"),
            Ok(PttConfig::Rigctld) => Ok("rigctld"),
            Ok(
                PttConfig::Tci
                | PttConfig::Serial { .. }
                | PttConfig::Gpio { .. }
                | PttConfig::Cm108 { .. },
            ) => anyhow::bail!(
                "PTT method {:?} from {} is coppad-only: coppa tx and coppa tune support \"none\", \"vox\" or \"rigctld\"; pass --ptt to override",
                self.ptt.value,
                self.ptt.source
            ),
            Err(error) => anyhow::bail!(
                "PTT method {:?} from {}: {error}",
                self.ptt.value,
                self.ptt.source
            ),
        }
    }
    /// COP-334: the layered PTT lead and tail as durations, refusing either
    /// above [`MAX_PTT_DELAY_MS`] and naming the flag, variable or file key
    /// it came from. Live path only: `cmd_tx` and `cmd_tune` call it before
    /// PTT is built, so an out-of-range value never contacts rigctld or keys.
    pub fn ptt_delays(&self) -> Result<(std::time::Duration, std::time::Duration)> {
        for (name, delay) in [("lead", &self.lead), ("tail", &self.tail)] {
            if delay.value > MAX_PTT_DELAY_MS {
                anyhow::bail!(
                    "PTT {name} of {} ms from {} is outside 0-{MAX_PTT_DELAY_MS} ms: coppa would hold PTT with no audio for the whole {name}",
                    delay.value,
                    delay.source
                );
            }
        }
        Ok((
            std::time::Duration::from_millis(self.lead.value),
            std::time::Duration::from_millis(self.tail.value),
        ))
    }
    pub fn frequency_evidence(&self) -> Result<Option<coppa_radio::band::FrequencyEvidence>> {
        let freq_key = self
            .frequency_hz
            .as_ref()
            .map_or("--frequency-hz".to_owned(), |v| v.source.to_string());
        let band_key = self
            .band
            .as_ref()
            .map_or("--band".to_owned(), |v| v.source.to_string());
        crate::cli_frequency_evidence(
            self.frequency_hz.as_ref().map(|v| v.value),
            self.band.as_ref().map(|v| v.value.as_str()),
            &freq_key,
            &band_key,
        )
    }
    pub fn print_verbose(&self) {
        if let Some(device) = &self.device {
            eprintln!("[verbose] Device: {} ({})", device.value, device.source);
        }
        if let Some(id) = &self.device_id {
            eprintln!("[verbose] Device ID: {id} (--device-id)");
        }
        eprintln!("[verbose] PTT: {} ({})", self.ptt.value, self.ptt.source);
        eprintln!(
            "[verbose] rigctld: {} ({})",
            self.rigctld.value, self.rigctld.source
        );
        eprintln!(
            "[verbose] PTT lead: {} ms ({})",
            self.lead.value, self.lead.source
        );
        eprintln!(
            "[verbose] PTT tail: {} ms ({})",
            self.tail.value, self.tail.source
        );
        eprintln!(
            "[verbose] Max TX duration: {} s ({})",
            self.max_tx.value, self.max_tx.source
        );
        if let Some(freq) = &self.frequency_hz {
            eprintln!("[verbose] Frequency: {} Hz ({})", freq.value, freq.source);
        }
        if let Some(band) = &self.band {
            eprintln!("[verbose] Band: {} ({})", band.value, band.source);
        }
    }
    #[cfg(test)]
    pub fn test_values(
        device: Option<&str>,
        ptt: &str,
        rigctld: &str,
        lead: u64,
        tail: u64,
        frequency_hz: Option<u64>,
        band: Option<&str>,
    ) -> Self {
        Self {
            device: device.map(|v| Setting::new(v.into(), Source::Flag("device"))),
            device_id: None,
            output_channel: 0,
            ptt: Setting::new(ptt.into(), Source::Flag("ptt")),
            rigctld: Setting::new(rigctld.into(), Source::Flag("rigctld")),
            lead: Setting::new(lead, Source::Flag("ptt-lead-ms")),
            tail: Setting::new(tail, Source::Flag("ptt-tail-ms")),
            max_tx: Setting::new(DEFAULT_MAX_TX_DURATION_S, Source::Default),
            frequency_hz: frequency_hz.map(|v| Setting::new(v, Source::Flag("frequency-hz"))),
            band: band.map(|v| Setting::new(v.into(), Source::Flag("band"))),
        }
    }
}

/// A validated live key-down interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyDown {
    pub lead: Duration,
    pub tail: Duration,
    pub max: Duration,
}

pub fn print_setting<T: fmt::Display>(name: &str, setting: &Option<Setting<T>>) {
    if let Some(setting) = setting {
        eprintln!("[verbose] {name}: {} ({})", setting.value, setting.source);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn max_tx_duration_comes_from_the_file_or_the_default() {
        let rig = Layers::for_test(CliEnv::default(), SharedSettings::default())
            .rig(&RigArgs::default())
            .unwrap();
        assert_eq!(rig.max_tx.value, 30);
        assert_eq!(rig.max_tx.source, Source::Default);
        let file = SharedSettings {
            max_tx_duration_s: Some(90),
            ..Default::default()
        };
        let rig = Layers::for_test(CliEnv::default(), file)
            .rig(&RigArgs::default())
            .unwrap();
        assert_eq!(rig.max_tx.value, 90);
        assert_eq!(
            rig.max_tx.source.to_string(),
            "[radio] max_tx_duration_s in station.toml"
        );
        assert_eq!(ENV_VARS.len(), 10);
        assert!(ENV_VARS.iter().all(|name| !name.contains("MAX_TX")));
    }

    #[test]
    fn key_down_checks_the_ptt_ceiling_first() {
        let file = SharedSettings {
            max_tx_duration_s: Some(0),
            ..Default::default()
        };
        let rig = Layers::for_test(CliEnv::default(), file)
            .rig(&RigArgs {
                ptt_lead_ms: Some(45_000),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(rig.key_down(Duration::from_secs(1)).unwrap_err().to_string(), "PTT lead of 45000 ms from --ptt-lead-ms is outside 0-5000 ms: coppa would hold PTT with no audio for the whole lead");
    }

    #[test]
    fn key_down_refuses_a_limit_outside_1_to_3600() {
        for value in [0, 3601, u64::MAX] {
            let file = SharedSettings {
                max_tx_duration_s: Some(value),
                ..Default::default()
            };
            let rig = Layers::for_test(CliEnv::default(), file)
                .rig(&RigArgs::default())
                .unwrap();
            assert_eq!(rig.key_down(Duration::from_secs(1)).unwrap_err().to_string(), format!("max TX duration of {value} s from [radio] max_tx_duration_s in station.toml is outside 1-3600 s, the range coppad accepts"));
        }
    }

    #[test]
    fn key_down_refuses_delays_that_fill_the_limit_naming_each_source() {
        let file = SharedSettings {
            max_tx_duration_s: Some(10),
            ptt_pre_delay_ms: Some(5000),
            ptt_tail_delay_ms: Some(5000),
            ..Default::default()
        };
        let rig = Layers::for_test(CliEnv::default(), file)
            .rig(&RigArgs::default())
            .unwrap();
        assert_eq!(rig.key_down(Duration::ZERO).unwrap_err().to_string(), "PTT lead 5000 ms ([radio] ptt_pre_delay_ms in station.toml) + tail 5000 ms ([radio] ptt_tail_delay_ms in station.toml) = 10000 ms must be less than the 10 s max TX duration ([radio] max_tx_duration_s in station.toml): coppa would hold PTT with no audio for the whole limit");
        let file = SharedSettings {
            max_tx_duration_s: Some(10),
            ..Default::default()
        };
        let env = CliEnv::from_pairs([("COPPA_PTT_TAIL_MS", "5000".into())]);
        let rig = Layers::for_test(env, file)
            .rig(&RigArgs {
                ptt_lead_ms: Some(5000),
                ..Default::default()
            })
            .unwrap();
        let err = rig.key_down(Duration::ZERO).unwrap_err().to_string();
        assert!(
            err.contains("--ptt-lead-ms") && err.contains("COPPA_PTT_TAIL_MS"),
            "{err}"
        );
        let file = SharedSettings {
            max_tx_duration_s: Some(10),
            ptt_pre_delay_ms: Some(4999),
            ptt_tail_delay_ms: Some(5000),
            ..Default::default()
        };
        let rig = Layers::for_test(CliEnv::default(), file)
            .rig(&RigArgs::default())
            .unwrap();
        assert!(rig.key_down(Duration::ZERO).is_ok());
    }

    #[test]
    fn key_down_refuses_a_transmission_longer_than_the_limit() {
        let rig = Layers::for_test(CliEnv::default(), SharedSettings::default())
            .rig(&RigArgs::default())
            .unwrap();
        assert_eq!(
            rig.key_down(Duration::from_millis(29_750)).unwrap(),
            KeyDown {
                lead: Duration::from_millis(50),
                tail: Duration::from_millis(200),
                max: Duration::from_secs(30)
            }
        );
        assert_eq!(rig.key_down(Duration::from_millis(29_760)).unwrap_err().to_string(), "coppa would key PTT for 30.01 s (0.05 s lead + 29.76 s audio + 0.20 s tail), more than the 30 s max TX duration (default): raise [radio] max_tx_duration_s or shorten the transmission");
        assert!(rig
            .key_down(Duration::from_secs(60))
            .unwrap_err()
            .to_string()
            .contains("60.25 s (0.05 s lead + 60.00 s audio + 0.20 s tail)"));
        let file = SharedSettings {
            max_tx_duration_s: Some(10),
            ptt_pre_delay_ms: Some(3000),
            ..Default::default()
        };
        let rig = Layers::for_test(CliEnv::default(), file)
            .rig(&RigArgs::default())
            .unwrap();
        assert!(rig
            .key_down(Duration::from_millis(6930))
            .unwrap_err()
            .to_string()
            .contains("10.13 s (3.00 s lead + 6.93 s audio + 0.20 s tail)"));
    }

    #[test]
    fn defaults_and_help() {
        for name in ENV_VARS {
            assert!(SETTINGS_HELP.contains(name), "{name}");
        }
        let layers = Layers::for_test(CliEnv::default(), SharedSettings::default());
        assert!(layers.profile(None).unwrap().is_none());
        let rig = layers.rig(&RigArgs::default()).unwrap();
        assert_eq!(rig.ptt.value, "none");
        assert_eq!(rig.rigctld.value, "127.0.0.1:4532");
        assert_eq!(rig.lead.value, 50);
        assert_eq!(rig.tail.value, 200);
        assert_eq!(rig.max_tx.value, 30);
        assert_eq!(rig.max_tx.source, Source::Default);
        assert_eq!(
            rig.key_down(Duration::from_secs(1)).unwrap(),
            KeyDown {
                lead: Duration::from_millis(50),
                tail: Duration::from_millis(200),
                max: Duration::from_secs(30)
            }
        );
        assert!(SETTINGS_HELP.contains(&format!("[radio] max_tx_duration_s ({MIN_MAX_TX_DURATION_S}-{MAX_MAX_TX_DURATION_S}, default {DEFAULT_MAX_TX_DURATION_S})")));
        assert!(rig.device.is_none());
        assert!(rig.frequency_hz.is_none());
        assert!(rig.band.is_none());
        assert_eq!(rig.ptt.source, Source::Default);
        assert_eq!(rig.lead.source, Source::Default);
        assert_eq!(
            rig.ptt_delays().unwrap(),
            (Duration::from_millis(50), Duration::from_millis(200))
        );
        for key in ["ptt_pre_delay_ms", "ptt_tail_delay_ms"] {
            let row = format!("[radio] {key} (0-{MAX_PTT_DELAY_MS})");
            assert!(SETTINGS_HELP.contains(&row), "{row}");
        }
    }
    #[test]
    fn precedence_and_direction() {
        let shared = SharedSettings {
            callsign: Some("FILE".into()),
            profile: Some("HF_ROBUST".into()),
            input_device: Some("input".into()),
            output_device: Some("output".into()),
            ..Default::default()
        };
        let env = CliEnv::from_pairs([
            ("COPPA_CALLSIGN", OsString::from("ENV")),
            ("COPPA_DEVICE", OsString::from("env device")),
        ]);
        let layers = Layers::for_test(env, shared);
        assert_eq!(layers.callsign(None).unwrap().unwrap().value, "ENV");
        assert_eq!(
            layers.callsign(None).unwrap().unwrap().source,
            Source::Env("COPPA_CALLSIGN")
        );
        assert_eq!(
            layers.callsign(Some("FLAG")).unwrap().unwrap().source,
            Source::Flag("callsign")
        );
        assert_eq!(
            layers.callsign(Some("FLAG")).unwrap().unwrap().value,
            "FLAG"
        );
        assert_eq!(layers.profile(None).unwrap().unwrap().value, "HF_ROBUST");
        assert_eq!(
            layers.profile(None).unwrap().unwrap().source,
            layers.file_source("[engine] profile")
        );
        let file_only = Layers::for_test(
            CliEnv::default(),
            SharedSettings {
                input_device: Some("input".into()),
                output_device: Some("output".into()),
                ..Default::default()
            },
        );
        assert_eq!(
            file_only
                .device(None, Direction::Input)
                .unwrap()
                .unwrap()
                .value,
            "input"
        );
        assert_eq!(
            file_only
                .device(None, Direction::Output)
                .unwrap()
                .unwrap()
                .value,
            "output"
        );
        assert_eq!(
            layers
                .device(None, Direction::Input)
                .unwrap()
                .unwrap()
                .value,
            "env device"
        );
        assert_eq!(
            layers
                .device(Some("flag"), Direction::Output)
                .unwrap()
                .unwrap()
                .value,
            "flag"
        );
    }
    #[test]
    fn frequency_pair_and_bad_numbers() {
        let shared = SharedSettings {
            frequency_hz: Some(14_074_000),
            ..Default::default()
        };
        let layers = Layers::for_test(CliEnv::default(), shared);
        let rig = layers
            .rig(&RigArgs {
                band: Some("2m".into()),
                ..Default::default()
            })
            .unwrap();
        assert!(rig.frequency_hz.is_none());
        assert_eq!(rig.band.unwrap().value, "2m");
        let env = CliEnv::from_pairs([("COPPA_PTT_LEAD_MS", OsString::from("abc"))]);
        assert!(Layers::for_test(env, SharedSettings::default())
            .rig(&RigArgs::default())
            .is_err());
    }
    /// COP-64: `--device-id` is a flag, so it replaces an output device
    /// name from the file (or environment) rather than being combined with it.
    #[test]
    fn device_id_flag_replaces_a_layered_device_name() {
        let shared = SharedSettings {
            output_device: Some("file-device".into()),
            ..Default::default()
        };
        let layers = Layers::for_test(CliEnv::default(), shared);
        let rig = layers
            .rig(&RigArgs {
                device_id: Some("alsa:radio".into()),
                output_channel: 1,
                ..Default::default()
            })
            .unwrap();
        assert!(rig.device.is_none());
        assert_eq!(rig.device_id.as_deref(), Some("alsa:radio"));
        assert_eq!(rig.output_channel, 1);
        let rig = layers.rig(&RigArgs::default()).unwrap();
        assert_eq!(rig.device.unwrap().value, "file-device");
        assert!(rig.device_id.is_none());
    }
    #[test]
    fn tci_ptt_from_the_config_file_is_coppad_only() {
        let shared = SharedSettings {
            ptt_method: Some("tci".into()),
            ..Default::default()
        };
        let layers = Layers::for_test(CliEnv::default(), shared);
        let error = layers
            .rig(&RigArgs::default())
            .unwrap()
            .ptt_method()
            .unwrap_err();
        assert!(error.to_string().contains("coppad-only"));
    }
    #[test]
    fn ptt_compatibility() {
        let mut shared = SharedSettings {
            ptt_method: Some("Rigctld".into()),
            ..Default::default()
        };
        let layers = Layers::for_test(CliEnv::default(), shared.clone());
        assert_eq!(
            layers
                .rig(&RigArgs::default())
                .unwrap()
                .ptt_method()
                .unwrap(),
            "rigctld"
        );
        shared.ptt_method = Some("serial:/dev/ttyUSB0:dtr".into());
        let layers = Layers::for_test(CliEnv::default(), shared);
        assert!(layers
            .rig(&RigArgs::default())
            .unwrap()
            .ptt_method()
            .unwrap_err()
            .to_string()
            .contains("coppad-only"));
        let gpio = SharedSettings {
            ptt_method: Some("gpio:17".into()),
            ..Default::default()
        };
        let layers = Layers::for_test(CliEnv::default(), gpio);
        assert!(layers
            .rig(&RigArgs::default())
            .unwrap()
            .ptt_method()
            .unwrap_err()
            .to_string()
            .contains("coppad-only"));
        let cm108 = SharedSettings {
            ptt_method: Some("cm108:/dev/hidraw0".into()),
            ..Default::default()
        };
        let layers = Layers::for_test(CliEnv::default(), cm108);
        assert!(layers
            .rig(&RigArgs::default())
            .unwrap()
            .ptt_method()
            .unwrap_err()
            .to_string()
            .contains("coppad-only"));
        let env = CliEnv::from_pairs([("COPPA_PTT", OsString::from("bogus"))]);
        let layers = Layers::for_test(env, SharedSettings::default());
        let err = layers
            .rig(&RigArgs::default())
            .unwrap()
            .ptt_method()
            .unwrap_err();
        assert!(err.to_string().contains("COPPA_PTT"), "{err}");
        let flags = RigArgs {
            ptt: Some("Rigctld".into()),
            ..Default::default()
        };
        let err = layers.rig(&flags).unwrap().ptt_method().unwrap_err();
        assert!(
            err.to_string().contains("unrecognized --ptt value"),
            "{err}"
        );
    }
    #[test]
    fn all_rig_fields_obey_flag_environment_file_default_order() {
        let shared = SharedSettings {
            output_device: Some("file-device".into()),
            ptt_method: Some("vox".into()),
            rigctld_address: Some("file:4532".into()),
            ptt_pre_delay_ms: Some(75),
            ptt_tail_delay_ms: Some(500),
            frequency_hz: Some(14_074_000),
            band: Some("20m".into()),
            ..Default::default()
        };
        let file = Layers::for_test(CliEnv::default(), shared.clone());
        let rig = file.rig(&RigArgs::default()).unwrap();
        assert_eq!(rig.device.as_ref().unwrap().value, "file-device");
        assert_eq!(rig.ptt.value, "vox");
        assert_eq!(rig.rigctld.value, "file:4532");
        assert_eq!(rig.lead.value, 75);
        assert_eq!(rig.tail.value, 500);
        assert_eq!(rig.frequency_hz.as_ref().unwrap().value, 14_074_000);
        assert_eq!(rig.band.as_ref().unwrap().value, "20m");
        assert_eq!(
            rig.device.as_ref().unwrap().source,
            file.file_source("[audio] output_device")
        );
        assert_eq!(rig.ptt.source, file.file_source("[radio] ptt_method"));
        assert_eq!(
            rig.rigctld.source,
            file.file_source("[radio] rigctld_address")
        );
        assert_eq!(
            rig.lead.source,
            file.file_source("[radio] ptt_pre_delay_ms")
        );
        assert_eq!(
            rig.tail.source,
            file.file_source("[radio] ptt_tail_delay_ms")
        );
        assert_eq!(
            rig.frequency_hz.as_ref().unwrap().source,
            file.file_source("[radio] frequency_hz")
        );
        assert_eq!(
            rig.band.as_ref().unwrap().source,
            file.file_source("[radio] band")
        );
        let env = CliEnv::from_pairs([
            ("COPPA_DEVICE", OsString::from("env-device")),
            ("COPPA_PTT", OsString::from("rigctld")),
            ("COPPA_RIGCTLD", OsString::from("env:4532")),
            ("COPPA_PTT_LEAD_MS", OsString::from("80")),
            ("COPPA_PTT_TAIL_MS", OsString::from("600")),
            ("COPPA_FREQUENCY_HZ", OsString::from("144500000")),
            ("COPPA_BAND", OsString::from("2m")),
            ("COPPA_PROFILE", OsString::from("HF_ROBUST")),
        ]);
        let env_layers = Layers::for_test(env, shared);
        let rig = env_layers.rig(&RigArgs::default()).unwrap();
        assert_eq!(rig.device.as_ref().unwrap().value, "env-device");
        assert_eq!(rig.ptt.value, "rigctld");
        assert_eq!(rig.rigctld.value, "env:4532");
        assert_eq!(rig.lead.value, 80);
        assert_eq!(rig.tail.value, 600);
        assert_eq!(rig.frequency_hz.as_ref().unwrap().value, 144_500_000);
        assert_eq!(rig.band.as_ref().unwrap().value, "2m");
        assert_eq!(
            rig.device.as_ref().unwrap().source,
            Source::Env("COPPA_DEVICE")
        );
        assert_eq!(rig.ptt.source, Source::Env("COPPA_PTT"));
        assert_eq!(rig.rigctld.source, Source::Env("COPPA_RIGCTLD"));
        assert_eq!(rig.lead.source, Source::Env("COPPA_PTT_LEAD_MS"));
        assert_eq!(rig.tail.source, Source::Env("COPPA_PTT_TAIL_MS"));
        assert_eq!(
            rig.frequency_hz.as_ref().unwrap().source,
            Source::Env("COPPA_FREQUENCY_HZ")
        );
        assert_eq!(rig.band.as_ref().unwrap().source, Source::Env("COPPA_BAND"));
        let flags = RigArgs {
            device: Some("flag-device".into()),
            device_id: None,
            output_channel: 0,
            ptt: Some("none".into()),
            rigctld: Some("flag:4532".into()),
            ptt_lead_ms: Some(90),
            ptt_tail_ms: Some(700),
            frequency_hz: Some(50_000_000),
            band: Some("6m".into()),
        };
        let rig = env_layers.rig(&flags).unwrap();
        assert_eq!(rig.device.as_ref().unwrap().value, "flag-device");
        assert_eq!(rig.ptt.value, "none");
        assert_eq!(rig.rigctld.value, "flag:4532");
        assert_eq!(rig.lead.value, 90);
        assert_eq!(rig.tail.value, 700);
        assert_eq!(rig.frequency_hz.as_ref().unwrap().value, 50_000_000);
        assert_eq!(rig.band.as_ref().unwrap().value, "6m");
        assert_eq!(rig.device.as_ref().unwrap().source, Source::Flag("device"));
        assert_eq!(rig.ptt.source, Source::Flag("ptt"));
        assert_eq!(rig.rigctld.source, Source::Flag("rigctld"));
        assert_eq!(rig.lead.source, Source::Flag("ptt-lead-ms"));
        assert_eq!(rig.tail.source, Source::Flag("ptt-tail-ms"));
        assert_eq!(
            rig.frequency_hz.as_ref().unwrap().source,
            Source::Flag("frequency-hz")
        );
        assert_eq!(rig.band.as_ref().unwrap().source, Source::Flag("band"));
        assert_eq!(
            env_layers.profile(None).unwrap().unwrap().source,
            Source::Env("COPPA_PROFILE")
        );
        assert!(matches!(
            env_layers
                .profile(Some("VHF_FAST"))
                .unwrap()
                .unwrap()
                .source,
            Source::Flag("profile")
        ));
    }

    #[test]
    fn empty_and_malformed_environment_values_are_handled() {
        let env = CliEnv::from_pairs([
            ("COPPA_CALLSIGN", OsString::from("")),
            ("COPPA_PTT", OsString::from(" vox ")),
        ]);
        let shared = SharedSettings {
            callsign: Some("W5AU".into()),
            ..Default::default()
        };
        let layers = Layers::for_test(env, shared);
        assert_eq!(layers.callsign(None).unwrap().unwrap().value, "W5AU");
        assert_eq!(
            layers
                .rig(&RigArgs::default())
                .unwrap()
                .ptt_method()
                .unwrap(),
            "vox"
        );
        let env = CliEnv::from_pairs([("COPPA_FREQUENCY_HZ", OsString::from("7.0"))]);
        let err = Layers::for_test(env, SharedSettings::default())
            .rig(&RigArgs::default())
            .err()
            .unwrap();
        assert!(err.to_string().contains("COPPA_FREQUENCY_HZ"));
        let env = CliEnv::from_pairs([("COPPA_PROFILE", OsString::from("HF_STANDRD"))]);
        let err = Layers::for_test(env, SharedSettings::default())
            .profile(None)
            .err()
            .unwrap();
        assert!(err.to_string().contains("from COPPA_PROFILE"));
        let shared = SharedSettings {
            profile: Some("HF_STANDRD".into()),
            ..Default::default()
        };
        let err = Layers::for_test(CliEnv::default(), shared)
            .profile(None)
            .err()
            .unwrap();
        assert!(err.to_string().contains("[engine] profile in station.toml"));
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_environment_value_names_its_variable() {
        use std::os::unix::ffi::OsStringExt;
        let env = CliEnv::from_pairs([("COPPA_DEVICE", OsString::from_vec(vec![0xff]))]);
        let err = Layers::for_test(env, SharedSettings::default())
            .device(None, Direction::Input)
            .err()
            .unwrap();
        assert!(err.to_string().contains("COPPA_DEVICE"));
    }

    fn delays(env: CliEnv, shared: SharedSettings, flags: RigArgs) -> Result<(Duration, Duration)> {
        Layers::for_test(env, shared)
            .rig(&flags)
            .unwrap()
            .ptt_delays()
    }

    /// The name an error prints for the lead (`lead`) or the tail set from
    /// `source`: `"flag"`, `"env"` or `"file"`.
    fn source_name(lead: bool, source: &str) -> &'static str {
        match (lead, source) {
            (true, "flag") => "--ptt-lead-ms",
            (true, "env") => "COPPA_PTT_LEAD_MS",
            (true, "file") => "[radio] ptt_pre_delay_ms in station.toml",
            (false, "flag") => "--ptt-tail-ms",
            (false, "env") => "COPPA_PTT_TAIL_MS",
            (false, "file") => "[radio] ptt_tail_delay_ms in station.toml",
            _ => unreachable!("{source}"),
        }
    }

    /// The PTT delays with the lead (`lead`) or the tail set from every one
    /// of `sources` at once, so the layering picks the winner.
    fn layered_delays(lead: bool, sources: &[(&str, u64)]) -> Result<(Duration, Duration)> {
        let mut pairs = Vec::new();
        let mut shared = SharedSettings::default();
        let mut flags = RigArgs::default();
        for &(source, value) in sources {
            match (lead, source) {
                (true, "flag") => flags.ptt_lead_ms = Some(value),
                (false, "flag") => flags.ptt_tail_ms = Some(value),
                (true, "env") => pairs.push(("COPPA_PTT_LEAD_MS", value.to_string().into())),
                (false, "env") => pairs.push(("COPPA_PTT_TAIL_MS", value.to_string().into())),
                (true, "file") => shared.ptt_pre_delay_ms = Some(value),
                (false, "file") => shared.ptt_tail_delay_ms = Some(value),
                _ => unreachable!("{source}"),
            }
        }
        delays(CliEnv::from_pairs(pairs), shared, flags)
    }

    fn refusal(lead: bool, value: u64, source: &str) -> String {
        let which = if lead { "lead" } else { "tail" };
        format!(
            "PTT {which} of {value} ms from {source} is outside 0-5000 ms: coppa would hold PTT with no audio for the whole {which}"
        )
    }

    /// COP-334: 0 through 5000 ms is accepted for either delay from every
    /// source, and the other delay keeps its default.
    #[test]
    fn ptt_delays_accept_0_through_5000_from_every_source() {
        for lead in [true, false] {
            for source in ["flag", "env", "file"] {
                for value in [0, 1, 4999, 5000] {
                    let (got_lead, got_tail) = layered_delays(lead, &[(source, value)])
                        .unwrap_or_else(|e| panic!("{source} {value}: {e}"));
                    let (set, other, default) = if lead {
                        (got_lead, got_tail, DEFAULT_PTT_TAIL_MS)
                    } else {
                        (got_tail, got_lead, DEFAULT_PTT_LEAD_MS)
                    };
                    assert_eq!(set, Duration::from_millis(value), "{source} {value}");
                    assert_eq!(other, Duration::from_millis(default), "{source} {value}");
                }
            }
        }
    }

    /// COP-334: above 5000 ms either delay is refused with one line naming
    /// the flag, variable or file key it came from.
    #[test]
    fn ptt_delays_over_5000_are_refused_naming_their_source() {
        for lead in [true, false] {
            for source in ["flag", "env", "file"] {
                for value in [5001, 45_000, u64::MAX] {
                    let error = layered_delays(lead, &[(source, value)]).unwrap_err();
                    assert_eq!(
                        error.to_string(),
                        refusal(lead, value, source_name(lead, source))
                    );
                }
            }
        }
        let both = RigArgs {
            ptt_lead_ms: Some(45_000),
            ptt_tail_ms: Some(45_000),
            ..Default::default()
        };
        let error = delays(CliEnv::default(), SharedSettings::default(), both).unwrap_err();
        assert_eq!(error.to_string(), refusal(true, 45_000, "--ptt-lead-ms"));
    }

    /// COP-334: the range applies to the value that wins the layering, so an
    /// in-range flag or variable still overrides an out-of-range file value.
    #[test]
    fn the_winning_ptt_delay_is_the_one_checked() {
        for lead in [true, false] {
            let accepted = |sources: &[(&str, u64)]| {
                let (got_lead, got_tail) =
                    layered_delays(lead, sources).unwrap_or_else(|e| panic!("{sources:?}: {e}"));
                if lead {
                    got_lead
                } else {
                    got_tail
                }
            };
            let hundred = Duration::from_millis(100);
            assert_eq!(accepted(&[("file", 45_000), ("flag", 100)]), hundred);
            assert_eq!(accepted(&[("file", 45_000), ("env", 100)]), hundred);
            assert_eq!(accepted(&[("env", 45_000), ("flag", 100)]), hundred);
            let error = layered_delays(lead, &[("file", 100), ("flag", 45_000)]).unwrap_err();
            assert_eq!(
                error.to_string(),
                refusal(lead, 45_000, source_name(lead, "flag"))
            );
        }
    }
}
