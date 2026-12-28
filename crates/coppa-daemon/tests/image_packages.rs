//! COP-176: keep the DigiPi and X6100 image packages, their guides and the
//! upstream record in step with the real `coppad`.
//!
//! The DigiPi launcher and installer (`contrib/digipi/`) and the X6100 init
//! script (`contrib/buildroot/package/coppa/S97coppad`) run here in temporary
//! directories with environment overrides, so nothing needs root, a DigiPi or
//! a radio. Each config they write goes through `coppad --check`.
//!
//! Repo files are read at runtime (never `include_str!`), so the crate still
//! builds when packaged without `contrib/` or `docs/`; these tests need a
//! full checkout to run, like `service_files.rs`. They run bash, POSIX `sh`
//! and ALSA `null` PCMs, so they are Linux-only; CI's full suite runs on Linux.
#![cfg(target_os = "linux")]
// COP-142: the std-clock ban in clippy.toml targets event_loop only.
#![allow(clippy::disallowed_methods)]

const OPERATING: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/OPERATING.md");
const HOST_API: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/HOST-API.md");
const UPSTREAM: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../docs/tutorials/upstream-packages.md"
);
const README: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../README.md");
const DOCS_README: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/README.md");
const CONTRIB_README: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contrib/README.md");
const LIMITATIONS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/LIMITATIONS.md");

fn read_doc(path: &str) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
}

fn assert_mentions(doc: &str, path: &str, needles: &[&str]) {
    for needle in needles {
        assert!(
            doc.contains(needle),
            "{path} must mention {needle:?} (COP-176)"
        );
    }
}

/// AC3: the operator guide and the host API both describe the opt-in rule
/// that lets a phone open the dashboard by the host's IP address.
#[test]
fn docs_describe_the_address_origin_rule() {
    for path in [OPERATING, HOST_API] {
        let doc = read_doc(path);
        assert_mentions(&doc, path, &["websocket_allow_address_origin"]);
    }
    let operating = read_doc(OPERATING);
    // The restart-only list must name it: a reload cannot change the gate the
    // accept loop already holds.
    let restart_only = operating
        .split("\nRestart-only: ")
        .nth(1)
        .and_then(|rest| rest.split("\n\n").next())
        .expect("docs/OPERATING.md has a `Restart-only:` paragraph");
    assert!(
        restart_only.contains("websocket_allow_address_origin"),
        "docs/OPERATING.md's restart-only list must name websocket_allow_address_origin"
    );
}

/// AC13: the upstream record names both image repositories, says neither PR
/// is open, names what holds each one, lists the links every PR carries and
/// has an outcome table to fill in.
#[test]
fn upstream_record_lists_both_images_and_their_gates() {
    let doc = read_doc(UPSTREAM);
    assert_mentions(
        &doc,
        UPSTREAM,
        &[
            "https://github.com/craigerl/digipi",
            "https://github.com/OpenX6100/AetherX6100Buildroot",
            "**Not opened**",
            // The gates.
            "first public release",
            "Session throughput",
            "PTT interface in the X6100 GUI",
            // The DigiPi change list.
            "var/www/html/index.php",
            "COPPA HF Modem",
            "home/pi/pat.sh",
            "ExecStartPre",
            "etc/systemd/coppa.service",
            // The X6100 change list.
            "br2_external/package/coppa/",
            "br2_external/Config.in",
            "release.py buildroot-hash",
            // The three links.
            "releases/download/v<version>/coppa-<version>-armv7-unknown-linux-gnueabihf.tar.gz",
            "blob/v<version>/docs/tutorials/digipi.md",
            "The session log",
            // The outcome table.
            "| Image | Upstream PR | Opened | Outcome | coppa release | Image version | Hardware | Session log |",
        ],
    );
    assert_eq!(
        doc.matches("**Not opened**").count(),
        2,
        "both images need a status line"
    );
}

/// AC15: the guides and package directories are reachable from the READMEs,
/// and LIMITATIONS records the packages' gaps.
#[test]
fn docs_link_the_image_guides() {
    let readme = read_doc(README);
    assert_mentions(
        &readme,
        README,
        &[
            "(docs/tutorials/digipi.md)",
            "(docs/tutorials/x6100.md)",
            "(docs/tutorials/upstream-packages.md)",
        ],
    );
    let docs_readme = read_doc(DOCS_README);
    assert_mentions(
        &docs_readme,
        DOCS_README,
        &[
            "(tutorials/digipi.md)",
            "(tutorials/x6100.md)",
            "(tutorials/upstream-packages.md)",
        ],
    );
    let contrib = read_doc(CONTRIB_README);
    assert_mentions(
        &contrib,
        CONTRIB_README,
        &[
            "(digipi/README.md)",
            "(buildroot/README.md)",
            "(../docs/tutorials/digipi.md)",
            "(../docs/tutorials/x6100.md)",
        ],
    );
    let limitations = read_doc(LIMITATIONS);
    assert!(
        limitations
            .lines()
            .any(|l| l == "## COP-176 image packages"),
        "docs/LIMITATIONS.md needs a `## COP-176 image packages` section"
    );
}

/// COP-176: the DigiPi package in `contrib/digipi/`. The launcher and the
/// installer run under `bash` with their documented environment overrides, so
/// nothing needs root, a DigiPi or a sound card; the rendered config goes
/// through the real `coppad --check`.
mod digipi {
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const DIGIPI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contrib/digipi");
    const LAUNCHER: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contrib/digipi/coppa.sh");
    const TEMPLATE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contrib/digipi/coppad.toml.template"
    );
    const UNIT: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contrib/digipi/coppa.service"
    );
    const GUIDE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../docs/tutorials/digipi.md"
    );
    const PAT_GUIDE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/PAT.md");

    /// The five files the release archives carry in `contrib/digipi/`.
    const DIGIPI_FILES: [&str; 5] = [
        "README.md",
        "coppa.service",
        "coppa.sh",
        "coppad.toml.template",
        "install.sh",
    ];

    const CHECK_OK: &str = "Configuration syntax and field types OK.";

    /// DigiPi's `/home/pi/localize.env`, as its setup page writes it.
    const LOCALIZE: &str = "NEWCALL=KX6XXX\nNEWGRID=CN99mv\nNEWDISPLAYTYPE=none\n";

    /// `/proc/asound/cards` on a Pi with its headphone jack and a USB codec.
    const CARDS_USB: &str = concat!(
        " 0 [Headphones     ]: bcm2835_headpho - bcm2835 Headphones\n",
        "                      bcm2835 Headphones\n",
        " 1 [Device         ]: USB-Audio - USB Audio Device\n",
        "                      C-Media Electronics Inc. USB Audio Device at usb-0000:01:00.0-1.2, full speed\n",
    );

    /// The same Pi with no USB sound card plugged in.
    const CARDS_NO_USB: &str = concat!(
        " 0 [Headphones     ]: bcm2835_headpho - bcm2835 Headphones\n",
        "                      bcm2835 Headphones\n",
        " 1 [vc4hdmi        ]: vc4-hdmi - vc4-hdmi\n",
        "                      vc4-hdmi\n",
    );

    /// What the installer prints, as `docs/tutorials/digipi.md` shows it.
    const INSTALLED: [&str; 3] = [
        "Installed /usr/local/bin/coppad and /usr/local/bin/coppa (coppa 0.13.0, armv7-unknown-linux-gnueabihf)",
        "Installed /home/pi/coppa.sh and /home/pi/.config/coppa/coppad.toml.template",
        "Installed /etc/systemd/system/coppa.service. It is not enabled: start coppa from the DigiPi menu, or run: sudo systemctl start coppa",
    ];
    const REFUSED_ARMV6: &str = "install.sh: coppa has no build for ARMv6 (uname -m prints armv6l). A Pi Zero W or Pi 1 cannot run it.";
    const REFUSED_ARM64: &str = "install.sh: this archive is for armhf, but this system is arm64. Download coppa-0.13.0-aarch64-unknown-linux-gnu.tar.gz instead.";
    const REFUSED_NOT_ROOT: &str =
        "install.sh: run this with sudo; it writes /usr/local/bin, /home/pi and /etc/systemd/system.";

    /// The archive directory the installer tests extract.
    const ARCHIVE_ROOT: &str = "coppa-0.13.0-armv7-unknown-linux-gnueabihf";

    fn read(path: &str) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {path}: {e}"))
    }

    fn mode(path: &Path) -> u32 {
        std::fs::metadata(path)
            .unwrap_or_else(|e| panic!("stat {}: {e}", path.display()))
            .permissions()
            .mode()
            & 0o777
    }

    /// A uniquely named directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "coppa-digipi-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temporary directory");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The launcher with every DigiPi path pointed into `dir`, the given
    /// `localize.env` and `/proc/asound/cards`, no banner and no rigctld wait.
    fn launcher(dir: &Path, localize: &str, cards: &str) -> Command {
        std::fs::write(dir.join("localize.env"), localize).expect("write localize.env");
        std::fs::write(dir.join("cards"), cards).expect("write cards");
        let mut cmd = Command::new("bash");
        cmd.arg(LAUNCHER)
            .env("COPPA_LOCALIZE", dir.join("localize.env"))
            .env("COPPA_TEMPLATE", TEMPLATE)
            .env("COPPA_CONFIG_DIR", dir.join("config"))
            .env("COPPA_ASOUND_CARDS", dir.join("cards"))
            .env("COPPA_HOSTNAME", "digipi")
            .env("COPPAD", env!("CARGO_BIN_EXE_coppad"))
            .env("COPPA_BANNER", dir.join("no-digibanner.py"))
            .env("COPPA_RIGCTLD_WAIT", "0")
            .current_dir(dir);
        cmd
    }

    fn run(cmd: &mut Command) -> Output {
        cmd.output().expect("run bash")
    }

    /// Render with `--render-only` and require success; returns the config.
    fn render(dir: &Path, localize: &str, cards: &str) -> toml::Value {
        let out = run(launcher(dir, localize, cards).arg("--render-only"));
        assert!(
            out.status.success(),
            "coppa.sh --render-only failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = std::fs::read_to_string(dir.join("config/coppad.toml"))
            .expect("coppa.sh wrote config/coppad.toml");
        let table: toml::Table = toml::from_str(&text)
            .unwrap_or_else(|e| panic!("rendered config is not TOML: {e}\n{text}"));
        toml::Value::Table(table)
    }

    fn get<'a>(config: &'a toml::Value, table: &str, key: &str) -> &'a toml::Value {
        config
            .get(table)
            .and_then(|t| t.get(key))
            .unwrap_or_else(|| panic!("rendered config has no [{table}] {key}"))
    }

    fn get_str<'a>(config: &'a toml::Value, table: &str, key: &str) -> &'a str {
        get(config, table, key)
            .as_str()
            .unwrap_or_else(|| panic!("[{table}] {key} is not a string"))
    }

    fn is_token(token: &str) -> bool {
        token.len() == 64
            && token
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    }

    #[test]
    fn digipi_launcher_renders_a_config_coppad_accepts() {
        let dir = TempDir::new("render");
        let config = render(dir.path(), LOCALIZE, CARDS_USB);
        let path = dir.path().join("config/coppad.toml");

        let out = Command::new(env!("CARGO_BIN_EXE_coppad"))
            .arg("--config")
            .arg(&path)
            .arg("--check")
            .env_remove("RUST_LOG")
            .output()
            .expect("run coppad --check");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains(CHECK_OK),
            "coppad --check refused the rendered DigiPi config: {stdout}{}",
            String::from_utf8_lossy(&out.stderr)
        );

        let card = "alsa:plughw:CARD=Device,DEV=0";
        assert_eq!(get_str(&config, "audio", "input_device_id"), card);
        assert_eq!(get_str(&config, "audio", "output_device_id"), card);
        assert_eq!(get_str(&config, "radio", "ptt_method"), "rigctld");
        assert_eq!(
            get_str(&config, "radio", "rigctld_address"),
            "127.0.0.1:4532"
        );
        // Pat's varahf transport on DigiPi points at localhost:8300.
        assert_eq!(get_str(&config, "host", "bind_address"), "127.0.0.1");
        assert_eq!(get(&config, "host", "vara_enabled").as_bool(), Some(true));
        assert_eq!(
            get(&config, "host", "vara_command_port").as_integer(),
            Some(8300)
        );
        assert_eq!(
            get(&config, "host", "vara_data_port").as_integer(),
            Some(8301)
        );
        // The dashboard, reachable from a phone on DigiPi's Wi-Fi.
        assert_eq!(
            get(&config, "host", "websocket_enabled").as_bool(),
            Some(true)
        );
        assert_eq!(
            get_str(&config, "host", "websocket_bind_address"),
            "0.0.0.0"
        );
        assert_eq!(
            get(&config, "host", "websocket_port").as_integer(),
            Some(8400)
        );
        let token = get_str(&config, "host", "websocket_token");
        assert!(is_token(token), "token {token:?} is not 64 hex characters");
        let saved = std::fs::read_to_string(dir.path().join("config/websocket-token"))
            .expect("coppa.sh saved the token");
        assert_eq!(saved.trim(), token, "config and token file disagree");
        let origins: Vec<&str> = get(&config, "host", "websocket_allowed_origins")
            .as_array()
            .expect("websocket_allowed_origins is an array")
            .iter()
            .map(|v| v.as_str().expect("origin is a string"))
            .collect();
        assert_eq!(origins, ["http://digipi.local:8400"]);
        assert_eq!(
            get(&config, "host", "websocket_allow_address_origin").as_bool(),
            Some(true)
        );
        assert_eq!(get_str(&config, "engine", "callsign"), "KX6XXX");
        assert_eq!(get_str(&config, "engine", "grid"), "CN99mv");
    }

    #[test]
    fn digipi_launcher_picks_the_usb_card_else_card_0() {
        let cases = [
            (CARDS_USB, "Device"),
            (CARDS_NO_USB, "Headphones"),
            // The first USB card wins, wherever it sits in the list.
            (
                concat!(
                    " 0 [Headphones     ]: bcm2835_headpho - bcm2835 Headphones\n",
                    "                      bcm2835 Headphones\n",
                    " 1 [vc4hdmi        ]: vc4-hdmi - vc4-hdmi\n",
                    "                      vc4-hdmi\n",
                    " 2 [CODEC          ]: USB-Audio - USB Audio CODEC\n",
                    "                      Burr-Brown from TI USB Audio CODEC at usb-0000:01:00.0-1.3, full speed\n",
                    " 3 [Device         ]: USB-Audio - USB Audio Device\n",
                    "                      C-Media Electronics Inc. USB Audio Device at usb-0000:01:00.0-1.2, full speed\n",
                ),
                "CODEC",
            ),
        ];
        for (cards, id) in cases {
            let dir = TempDir::new("card");
            let config = render(dir.path(), LOCALIZE, cards);
            let want = format!("alsa:plughw:CARD={id},DEV=0");
            assert_eq!(get_str(&config, "audio", "input_device_id"), want);
            assert_eq!(get_str(&config, "audio", "output_device_id"), want);
        }
    }

    #[test]
    fn digipi_launcher_refuses_values_it_cannot_quote() {
        let bad_card = concat!(
            " 0 [Headphones     ]: bcm2835_headpho - bcm2835 Headphones\n",
            "                      bcm2835 Headphones\n",
            " 1 [Dev\"ice        ]: USB-Audio - USB Audio Device\n",
            "                      USB Audio Device\n",
        );
        let cases: [(&str, &str, &str, &str); 6] = [
            (
                "a callsign with a quote",
                "NEWCALL='KX6\"X'\nNEWGRID=CN99mv\n",
                CARDS_USB,
                "digipi",
            ),
            (
                "an empty callsign",
                "NEWCALL=\nNEWGRID=CN99mv\n",
                CARDS_USB,
                "digipi",
            ),
            (
                "a grid with a space",
                "NEWCALL=KX6XXX\nNEWGRID='CN 99'\n",
                CARDS_USB,
                "digipi",
            ),
            ("a card id with a quote", LOCALIZE, bad_card, "digipi"),
            ("a host name with a dot", LOCALIZE, CARDS_USB, "digi.pi"),
            (
                "a cards file with no card",
                LOCALIZE,
                "--- no soundcards ---\n",
                "digipi",
            ),
        ];
        for (what, localize, cards, host) in cases {
            let dir = TempDir::new("refuse");
            let out = run(launcher(dir.path(), localize, cards)
                .env("COPPA_HOSTNAME", host)
                .arg("--render-only"));
            let stderr = String::from_utf8_lossy(&out.stderr);
            assert!(!out.status.success(), "coppa.sh accepted {what}");
            assert!(
                stderr.starts_with("coppa.sh: "),
                "{what}: the refusal must be one `coppa.sh:` line, got {stderr:?}"
            );
            assert!(
                !dir.path().join("config/coppad.toml").exists(),
                "{what}: coppa.sh wrote a config it then refused"
            );
        }
        // The message names the value and the file, as the guide shows.
        let dir = TempDir::new("refuse-message");
        let out = run(launcher(dir.path(), "NEWCALL='KX6\"X'\n", CARDS_USB).arg("--render-only"));
        let localize = dir.path().join("localize.env");
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            format!(
                "coppa.sh: NEWCALL \"KX6\"X\" in {} is not a callsign coppa can use (letters, digits, / and - only)\n",
                localize.display()
            )
        );
        let out = run(launcher(dir.path(), LOCALIZE, "").arg("--render-only"));
        assert_eq!(
            String::from_utf8_lossy(&out.stderr),
            format!(
                "coppa.sh: no sound card in {}\n",
                dir.path().join("cards").display()
            )
        );
    }

    #[test]
    fn digipi_launcher_keeps_its_token_and_file_modes() {
        let dir = TempDir::new("token");
        let first = render(dir.path(), LOCALIZE, CARDS_USB);
        let first = get_str(&first, "host", "websocket_token").to_string();
        let second = render(dir.path(), LOCALIZE, CARDS_USB);
        assert_eq!(
            get_str(&second, "host", "websocket_token"),
            first,
            "a second start must keep the token the phone already has"
        );
        assert!(is_token(&first));

        let config_dir = dir.path().join("config");
        assert_eq!(mode(&config_dir), 0o700, "config directory mode");
        assert_eq!(mode(&config_dir.join("coppad.toml")), 0o600, "config mode");
        assert_eq!(
            mode(&config_dir.join("websocket-token")),
            0o600,
            "token file mode"
        );
        assert!(!config_dir.join("coppad.toml.tmp").exists());

        // A damaged token file is replaced, not copied into the config.
        std::fs::write(config_dir.join("websocket-token"), "not-a-token\n").expect("damage token");
        let third = render(dir.path(), LOCALIZE, CARDS_USB);
        let third = get_str(&third, "host", "websocket_token");
        assert!(is_token(third) && third != first);

        // --render-only never starts coppad, so a missing coppad is fine.
        let out = run(launcher(dir.path(), LOCALIZE, CARDS_USB)
            .env("COPPAD", dir.path().join("no-such-coppad"))
            .arg("--render-only"));
        assert!(
            out.status.success(),
            "--render-only must not need coppad: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Every `key=value` line of a systemd unit as `(section, key, value)`.
    fn unit_entries(text: &str) -> Vec<(String, String, String)> {
        let mut section = String::new();
        let mut entries = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                section = line[1..line.len() - 1].to_string();
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                entries.push((
                    section.clone(),
                    key.trim().to_string(),
                    value.trim().to_string(),
                ));
            }
        }
        entries
    }

    /// The single value of `key` in `section`.
    fn unit_value(entries: &[(String, String, String)], section: &str, key: &str) -> String {
        let values: Vec<&String> = entries
            .iter()
            .filter(|(s, k, _)| s == section && k == key)
            .map(|(_, _, v)| v)
            .collect();
        assert_eq!(
            values.len(),
            1,
            "contrib/digipi/coppa.service must set [{section}] {key} exactly once, found {values:?}"
        );
        values[0].clone()
    }

    #[test]
    fn digipi_unit_matches_the_menu_and_ptt_contracts() {
        let entries = unit_entries(&read(UNIT));
        // DigiPi's menu runs each modem as a /home/pi/<name>.sh launcher as pi.
        assert_eq!(
            unit_value(&entries, "Service", "ExecStart"),
            "/home/pi/coppa.sh"
        );
        assert_eq!(unit_value(&entries, "Service", "User"), "pi");
        // coppad keys the radio through DigiPi's rigctld.
        for key in ["Requires", "After"] {
            let value = unit_value(&entries, "Unit", key);
            assert!(
                value.split_whitespace().any(|u| u == "rigctld.service"),
                "[Unit] {key} must name rigctld.service, found {value:?}"
            );
        }
        // One sound-card program at a time: stop the others first. This list is
        // DigiPi's etc/systemd/mercury.service ExecStartPre, plus mercury.
        let stop = unit_value(&entries, "Service", "ExecStartPre");
        let units = stop
            .strip_prefix("-+/usr/bin/systemctl stop ")
            .unwrap_or_else(|| {
                panic!(
                    "ExecStartPre must be `-+/usr/bin/systemctl stop ...` (as root, failures \
                     tolerated), found {stop:?}"
                )
            });
        let units: Vec<&str> = units.split_whitespace().collect();
        for unit in [
            "fldigi",
            "sstv",
            "wsjtx",
            "tnc300b",
            "digipeater",
            "ardop",
            "tnc",
            "node",
            "js8call",
            "winlinkrms",
            "tracker",
            "webchat",
            "mercury",
        ] {
            assert!(units.contains(&unit), "ExecStartPre must stop {unit}");
        }
        assert!(!units.contains(&"coppa"), "coppa must not stop itself");
        // coppad's PTT-release contract (tools/release/debian/coppad.service):
        // SIGTERM reaches coppad, which un-keys before it exits.
        assert_eq!(unit_value(&entries, "Service", "KillMode"), "process");
        assert_eq!(unit_value(&entries, "Service", "TimeoutStopSec"), "20");
        // A failed modem shows red in the DigiPi menu.
        assert_eq!(unit_value(&entries, "Service", "Restart"), "no");
        assert_eq!(
            unit_value(&entries, "Install", "WantedBy"),
            "multi-user.target"
        );

        // The launcher replaces itself with coppad, so systemd's SIGTERM
        // reaches coppad and not a shell that would leave it keyed.
        let launcher = read(LAUNCHER);
        let last = launcher
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty() && !l.starts_with('#'))
            .expect("launcher has a command");
        assert!(
            last.starts_with("exec \"$COPPAD\""),
            "the launcher must end in exec of coppad, found {last:?}"
        );
    }

    /// An extracted `coppa-0.13.0-armv7-unknown-linux-gnueabihf` archive in
    /// `dir`, with stub binaries and the repository's `contrib/digipi/`.
    fn fake_archive(dir: &Path) -> PathBuf {
        let root = dir.join(ARCHIVE_ROOT);
        let digipi = root.join("contrib/digipi");
        std::fs::create_dir_all(&digipi).expect("create archive tree");
        for name in ["coppa", "coppad"] {
            let path = root.join(name);
            std::fs::write(&path, format!("#!/bin/sh\necho stub {name}\n")).expect("stub");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod stub");
        }
        for name in DIGIPI_FILES {
            let to = digipi.join(name);
            std::fs::copy(Path::new(DIGIPI_DIR).join(name), &to)
                .unwrap_or_else(|e| panic!("copy contrib/digipi/{name}: {e}"));
            let mode = if name.ends_with(".sh") { 0o755 } else { 0o644 };
            std::fs::set_permissions(&to, std::fs::Permissions::from_mode(mode))
                .expect("chmod archive file");
        }
        root
    }

    fn installer(archive: &Path, install_root: &Path, machine: &str, arch: &str) -> Command {
        let mut cmd = Command::new("bash");
        cmd.arg(archive.join("contrib/digipi/install.sh"))
            .env("COPPA_INSTALL_ROOT", install_root)
            .env("COPPA_UNAME_M", machine)
            .env("COPPA_DPKG_ARCH", arch);
        cmd
    }

    fn is_empty_dir(path: &Path) -> bool {
        std::fs::read_dir(path)
            .expect("read install root")
            .next()
            .is_none()
    }

    #[test]
    fn digipi_installer_installs_from_its_archive_without_enabling() {
        let dir = TempDir::new("install");
        let archive = fake_archive(dir.path());
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).expect("create install root");

        let out = run(&mut installer(&archive, &root, "armv7l", "armhf"));
        assert!(
            out.status.success(),
            "install.sh failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(stdout.lines().collect::<Vec<_>>(), INSTALLED);

        for (path, want) in [
            ("usr/local/bin/coppad", 0o755),
            ("usr/local/bin/coppa", 0o755),
            ("home/pi/coppa.sh", 0o755),
            ("home/pi/.config/coppa", 0o700),
            ("home/pi/.config/coppa/coppad.toml.template", 0o644),
            ("etc/systemd/system/coppa.service", 0o644),
        ] {
            assert_eq!(mode(&root.join(path)), want, "mode of /{path}");
        }
        assert_eq!(
            std::fs::read_to_string(root.join("usr/local/bin/coppad")).expect("installed coppad"),
            "#!/bin/sh\necho stub coppad\n"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("home/pi/coppa.sh")).expect("launcher"),
            read(LAUNCHER)
        );
        assert_eq!(
            std::fs::read_to_string(root.join("home/pi/.config/coppa/coppad.toml.template"))
                .expect("template"),
            read(TEMPLATE)
        );
        assert_eq!(
            std::fs::read_to_string(root.join("etc/systemd/system/coppa.service")).expect("unit"),
            read(UNIT)
        );
        // Not enabled: the DigiPi menu starts one modem at a time.
        assert!(!root
            .join("etc/systemd/system/multi-user.target.wants")
            .exists());
        assert!(!root.join("home/pi/.config/coppa/coppad.toml").exists());

        // A reinstall keeps the token the phone has and the rendered config.
        let coppa_dir = root.join("home/pi/.config/coppa");
        std::fs::write(coppa_dir.join("websocket-token"), "kept token\n").expect("token");
        std::fs::write(coppa_dir.join("coppad.toml"), "# kept config\n").expect("config");
        let out = run(&mut installer(&archive, &root, "armv7l", "armhf"));
        assert!(out.status.success());
        assert_eq!(
            std::fs::read_to_string(coppa_dir.join("websocket-token")).expect("token"),
            "kept token\n"
        );
        assert_eq!(
            std::fs::read_to_string(coppa_dir.join("coppad.toml")).expect("config"),
            "# kept config\n"
        );
        assert!(!coppa_dir.join("coppad.toml.template.new").exists());

        // An edited template is where the user's settings live: a reinstall
        // keeps it and puts the release's template next to it.
        let template = coppa_dir.join("coppad.toml.template");
        std::fs::write(&template, "# my edits\n").expect("edit template");
        let out = run(&mut installer(&archive, &root, "armv7l", "armhf"));
        assert!(out.status.success());
        assert_eq!(
            std::fs::read_to_string(&template).expect("template"),
            "# my edits\n"
        );
        assert_eq!(
            std::fs::read_to_string(coppa_dir.join("coppad.toml.template.new"))
                .expect("new template"),
            read(TEMPLATE)
        );
        assert!(String::from_utf8_lossy(&out.stdout)
            .contains("Kept your edited /home/pi/.config/coppa/coppad.toml.template"));

        // A link pi could plant where the installer writes is refused.
        std::fs::remove_file(root.join("home/pi/coppa.sh")).expect("remove launcher");
        std::os::unix::fs::symlink(dir.path().join("elsewhere"), root.join("home/pi/coppa.sh"))
            .expect("plant link");
        let out = run(&mut installer(&archive, &root, "armv7l", "armhf"));
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("is a symbolic link"));
        assert!(!dir.path().join("elsewhere").exists());
    }

    #[test]
    fn digipi_installer_refuses_armv6_and_a_foreign_architecture() {
        let dir = TempDir::new("refuse-install");
        let archive = fake_archive(dir.path());
        let root = dir.path().join("root");
        std::fs::create_dir_all(&root).expect("create install root");

        for (machine, arch, message) in [
            ("armv6l", "armhf", REFUSED_ARMV6),
            ("aarch64", "arm64", REFUSED_ARM64),
        ] {
            let out = run(&mut installer(&archive, &root, machine, arch));
            assert_eq!(out.status.code(), Some(1), "{machine}/{arch} must exit 1");
            assert_eq!(
                String::from_utf8_lossy(&out.stderr).trim_end(),
                message,
                "{machine}/{arch}"
            );
            assert!(
                out.stdout.is_empty(),
                "{machine}/{arch} printed an install line"
            );
            assert!(is_empty_dir(&root), "{machine}/{arch} installed something");
        }

        // Without COPPA_INSTALL_ROOT, a non-root run is refused before any
        // write. Skipped when the test itself runs as root.
        let uid = Command::new("id").arg("-u").output().expect("run id -u");
        if String::from_utf8_lossy(&uid.stdout).trim() != "0" {
            let out =
                run(installer(&archive, &root, "armv7l", "armhf").env_remove("COPPA_INSTALL_ROOT"));
            assert_eq!(out.status.code(), Some(1));
            assert_eq!(
                String::from_utf8_lossy(&out.stderr).trim_end(),
                REFUSED_NOT_ROOT
            );
        }
    }

    #[test]
    fn digipi_guide_matches_the_shipped_files() {
        let guide = read(GUIDE);
        for needle in [
            "contrib/digipi/install.sh",
            "systemctl start coppa",
            "journalctl -u coppa",
            "localhost:8300",
            "varahf:///",
            "/home/pi/.config/coppa/websocket-token",
            "http://digipi.local:8400/",
            "Both stations must run coppa",
            "has not been run on a DigiPi",
            REFUSED_ARMV6,
            REFUSED_ARM64,
            REFUSED_NOT_ROOT,
        ] {
            assert!(
                guide.contains(needle),
                "docs/tutorials/digipi.md must contain {needle:?}"
            );
        }
        for line in INSTALLED {
            assert!(
                guide.contains(line),
                "docs/tutorials/digipi.md must show the installer's line {line:?}"
            );
        }
        // The throughput figure is docs/PAT.md's, not a new claim.
        let pat = read(PAT_GUIDE);
        let at = pat
            .find(" B/s")
            .expect("docs/PAT.md states a throughput in B/s");
        let figure_start = pat[..at]
            .rfind(|c: char| !c.is_ascii_digit())
            .map_or(0, |i| i + 1);
        let figure = &pat[figure_start..at + " B/s".len()];
        assert!(
            guide.contains(figure),
            "docs/tutorials/digipi.md must state docs/PAT.md's throughput {figure:?}"
        );
        // The guide's install line and the unit agree on the launcher path.
        assert!(guide.contains("/home/pi/coppa.sh"));
        assert!(read(UNIT).contains("ExecStart=/home/pi/coppa.sh"));
    }
}

/// COP-176: the X6100 Buildroot package (`contrib/buildroot/package/coppa/`).
/// The init script runs under `sh` with a stand-in `start-stop-daemon` first
/// on `PATH`, so nothing needs root or a real BusyBox; the config it creates
/// goes through the real `coppad --check`, and (with the audio backend) the
/// real coppad opens ALSA devices named as the image's `/etc/asound.conf`
/// names them.
mod x6100 {
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const PACKAGE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contrib/buildroot/package/coppa"
    );
    const GUIDE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/tutorials/x6100.md");
    const CHECK_OK: &str = "Configuration syntax and field types OK.\n\
                            Hardware and runtime settings were not checked.\n";

    /// Records its arguments, one call per line, and exits 0 without
    /// starting anything, so the tests stay deterministic.
    const STAND_IN_SSD: &str = "#!/bin/sh\nprintf '%s\\n' \"$*\" >>\"$SSD_LOG\"\nexit 0\n";

    fn read(path: &Path) -> String {
        std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
    }

    /// A uniquely named directory under the system temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "coppa-x6100-{tag}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temporary directory");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One scratch "image": a data dir, pidfile, log and the stand-in
    /// `start-stop-daemon`, with `S97coppad` run against them.
    struct Image {
        dir: TempDir,
    }

    impl Image {
        fn new(tag: &str) -> Self {
            let dir = TempDir::new(tag);
            let bin = dir.path().join("bin");
            std::fs::create_dir_all(&bin).unwrap();
            let ssd = bin.join("start-stop-daemon");
            std::fs::write(&ssd, STAND_IN_SSD).unwrap();
            chmod(&ssd, 0o755);
            Self { dir }
        }

        fn data_dir(&self) -> PathBuf {
            self.dir.path().join("mnt/coppa")
        }

        fn config(&self) -> PathBuf {
            self.data_dir().join("coppad.toml")
        }

        fn pidfile(&self) -> PathBuf {
            self.dir.path().join("coppad.pid")
        }

        fn log(&self) -> PathBuf {
            self.dir.path().join("coppad.log")
        }

        fn ssd_log(&self) -> PathBuf {
            self.dir.path().join("ssd.log")
        }

        /// The stand-in's recorded calls, one per line.
        fn ssd_calls(&self) -> Vec<String> {
            std::fs::read_to_string(self.ssd_log())
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        /// `sh S97coppad <action>`.
        fn run(&self, action: &str) -> Output {
            let path = format!(
                "{}:{}",
                self.dir.path().join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            );
            Command::new("sh")
                .arg(Path::new(PACKAGE).join("S97coppad"))
                .arg(action)
                .env("PATH", path)
                .env("SSD_LOG", self.ssd_log())
                .env("COPPA_DATA_DIR", self.data_dir())
                .env(
                    "COPPA_DEFAULT_CONFIG",
                    Path::new(PACKAGE).join("coppad.toml.default"),
                )
                .env("COPPA_PIDFILE", self.pidfile())
                .env("COPPA_LOG", self.log())
                .env("COPPAD", env!("CARGO_BIN_EXE_coppad"))
                .output()
                .expect("run S97coppad")
        }

        fn run_ok(&self, action: &str) -> String {
            let out = self.run(action);
            let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(
                out.status.success(),
                "S97coppad {action} exited with {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            stdout
        }
    }

    fn chmod(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// `[host] websocket_token` of a config.
    fn token(config: &Path) -> String {
        let value: toml::Value = toml::from_str(&read(config)).expect("config parses as TOML");
        value["host"]["websocket_token"]
            .as_str()
            .expect("websocket_token is a string")
            .to_string()
    }

    fn assert_hex_token(token: &str) {
        assert_eq!(token.len(), 64, "token {token:?} is not 64 characters");
        assert!(
            token
                .chars()
                .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
            "token {token:?} is not lowercase hex"
        );
    }

    fn coppad_check(config: &Path) -> String {
        let out = Command::new(env!("CARGO_BIN_EXE_coppad"))
            .arg("--config")
            .arg(config)
            .arg("--check")
            .env("NO_COLOR", "1")
            .output()
            .expect("run coppad --check");
        let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(
            out.status.success(),
            "coppad --check refused {}\n--- stdout ---\n{stdout}\n--- stderr ---\n{}",
            config.display(),
            String::from_utf8_lossy(&out.stderr)
        );
        stdout
    }

    #[test]
    fn x6100_init_script_creates_a_config_coppad_accepts() {
        let image = Image::new("create");
        let stdout = image.run_ok("start");
        assert_eq!(stdout, "Starting coppad: OK\n");

        let config = image.config();
        assert!(
            config.is_file(),
            "S97coppad did not create {}",
            config.display()
        );
        assert_eq!(mode(&config), 0o600, "the config holds the token");
        let text = read(&config);
        assert!(!text.contains("@TOKEN@"), "placeholder left in:\n{text}");
        assert_hex_token(&token(&config));

        let calls = image.ssd_calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let expected = format!(
            "-S -b -q -m -p {} -x /bin/sh -- -c exec \"{}\" --config \"{}\" >>\"{}\" 2>&1",
            image.pidfile().display(),
            env!("CARGO_BIN_EXE_coppad"),
            config.display(),
            image.log().display()
        );
        assert_eq!(calls[0], expected);

        assert_eq!(coppad_check(&config), CHECK_OK);
        // The packaged defaults the guide and the dashboard rely on.
        let value: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(
            value["audio"]["input_device_id"].as_str(),
            Some("alsa:mixcapture")
        );
        assert_eq!(
            value["audio"]["output_device_id"].as_str(),
            Some("alsa:mixplayback")
        );
        assert_eq!(value["radio"]["ptt_method"].as_str(), Some("none"));
        assert_eq!(value["host"]["vara_enabled"].as_bool(), Some(false));
        assert_eq!(
            value["host"]["websocket_bind_address"].as_str(),
            Some("0.0.0.0")
        );
        assert_eq!(value["host"]["websocket_port"].as_integer(), Some(8400));
        assert_eq!(
            value["host"]["websocket_allow_address_origin"].as_bool(),
            Some(true)
        );
        assert_eq!(value["engine"]["callsign"].as_str(), Some(""));
    }

    #[test]
    fn x6100_init_script_keeps_its_token_and_stops_by_pidfile() {
        let image = Image::new("keep");
        image.run_ok("start");
        let first = token(&image.config());
        // An operator's edit and the token both survive the next boot.
        let edited = read(&image.config()).replace("callsign = \"\"", "callsign = \"N0CALL\"");
        std::fs::write(image.config(), &edited).unwrap();
        assert_eq!(image.run_ok("start"), "Starting coppad: OK\n");
        assert_eq!(token(&image.config()), first);
        assert_eq!(read(&image.config()), edited);

        // A pidfile naming a process that is gone: stop signals through the
        // pidfile, then removes it.
        std::fs::write(image.pidfile(), "999999999\n").unwrap();
        assert_eq!(image.run_ok("stop"), "Stopping coppad: OK\n");
        assert!(!image.pidfile().exists(), "stop left the pidfile behind");

        let calls = image.ssd_calls();
        assert_eq!(calls.len(), 3, "{calls:?}");
        assert!(
            calls[0].starts_with("-S ") && calls[1].starts_with("-S "),
            "{calls:?}"
        );
        assert_eq!(
            calls[2],
            format!("-K -q -s TERM -p {}", image.pidfile().display())
        );
    }

    #[test]
    fn x6100_init_script_refuses_to_start_without_its_default() {
        let image = Image::new("no-default");
        let out = Command::new("sh")
            .arg(Path::new(PACKAGE).join("S97coppad"))
            .arg("start")
            .env("COPPA_DATA_DIR", image.data_dir())
            .env("COPPA_DEFAULT_CONFIG", image.dir.path().join("missing"))
            .env("COPPA_PIDFILE", image.pidfile())
            .env("COPPA_LOG", image.log())
            .env("COPPAD", env!("CARGO_BIN_EXE_coppad"))
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "Starting coppad: FAIL\n"
        );
        assert!(!image.config().exists());
    }

    #[test]
    fn x6100_guide_matches_the_shipped_files() {
        let guide = read(Path::new(GUIDE));
        for needle in [
            "br2_external/package/coppa",
            "BR2_PACKAGE_COPPA=y",
            "release.py buildroot-hash",
            "/mnt/coppa/coppad.toml",
            "http://coppad.local:8400/",
            "http://<radio address>:8400/",
            "Receive only",
            "ptt_method = \"none\"",
            "has not been built in a Buildroot tree",
            "has been run on a radio",
            "/etc/init.d/S97coppad",
            "/var/log/coppad.log",
            "websocket_allow_address_origin",
        ] {
            assert!(
                guide.contains(needle),
                "docs/tutorials/x6100.md does not mention {needle:?}"
            );
        }
        // The files the guide names are the ones the package ships.
        for file in ["Config.in", "coppa.mk", "coppad.toml.default", "S97coppad"] {
            assert!(Path::new(PACKAGE).join(file).is_file(), "{file} is missing");
        }
        let mk = read(&Path::new(PACKAGE).join("coppa.mk"));
        let version = mk
            .lines()
            .find_map(|l| l.strip_prefix("COPPA_VERSION = "))
            .expect("coppa.mk sets COPPA_VERSION");
        assert!(
            guide.contains(&format!("v={version};")),
            "the guide's download line does not use COPPA_VERSION {version}"
        );
        assert!(
            guide.contains(&format!("coppa {version}")),
            "the guide does not name coppa {version}"
        );
    }

    /// The image's `/etc/asound.conf` names its shared mixers `mixplayback`
    /// and `mixcapture` with these hints; here they are ALSA `null` PCMs in a
    /// scratch `$HOME/.asoundrc`.
    #[cfg(all(feature = "cpal-backend", feature = "websocket"))]
    #[test]
    fn x6100_default_config_opens_the_image_audio_names() {
        use std::io::Read;
        use std::process::Stdio;
        use std::time::{Duration, Instant};

        let image = Image::new("audio");
        let home = image.dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join(".asoundrc"),
            "pcm.mixplayback { type null; hint { show on; description \"X6100 playback mixer\" } }\n\
             pcm.mixcapture { type null; hint { show on; description \"X6100 capture mixer\" } }\n",
        )
        .unwrap();
        image.run_ok("start");

        // Only what a test host needs: loopback, an OS-picked port, no mDNS
        // (wiki/pages/daemon-test-ports.md).
        let config = read(&image.config());
        let edited = config
            .replace(
                "websocket_bind_address = \"0.0.0.0\"",
                "websocket_bind_address = \"127.0.0.1\"",
            )
            .replace("websocket_port = 8400", "websocket_port = 0")
            .replace("mdns_enabled = true", "mdns_enabled = false");
        assert_ne!(edited, config);
        let test_config = image.dir.path().join("test.toml");
        std::fs::write(&test_config, edited).unwrap();

        let log = image.dir.path().join("run.log");
        let mut child = Command::new(env!("CARGO_BIN_EXE_coppad"))
            .arg("--config")
            .arg(&test_config)
            .env("HOME", &home)
            .env("NO_COLOR", "1")
            .stdin(Stdio::null())
            .stdout(std::fs::File::create(&log).unwrap())
            .stderr(Stdio::null())
            .spawn()
            .expect("start coppad");
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut output = String::new();
        loop {
            output.clear();
            std::fs::File::open(&log)
                .unwrap()
                .read_to_string(&mut output)
                .unwrap();
            if output.contains("Daemon ready") {
                break;
            }
            if let Some(status) = child.try_wait().unwrap() {
                panic!("coppad exited with {status} before Daemon ready:\n{output}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("coppad did not log Daemon ready within 10 s:\n{output}");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = child.kill();
        let _ = child.wait();

        for needle in [
            "Audio input started device=\"X6100 capture mixer (alsa:mixcapture)\"",
            "Audio output started device=\"X6100 playback mixer (alsa:mixplayback)\"",
            "PTT method=\"none\"",
        ] {
            assert!(output.contains(needle), "missing {needle:?}:\n{output}");
        }
    }
}
