//! How the browser extension finds `tabkeeper serve` without a token pasted
//! into its settings: `serve` writes where it listens and its token to a
//! file only its user can read (`connection.json`, next to the config
//! file), and the browser runs `tabkeeper native-host` for the extension
//! (native messaging), which answers with them. `tabkeeper connect-browsers`
//! tells the browsers about the host, and that only the tabkeeper extension
//! may use it.

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

/// The host's name, as the extension asks for it.
pub const HOST_NAME: &str = "tabkeeper";

/// The extension's ID in Chrome and its kin: fixed by the public key in its
/// manifest (`extension/wxt.config.ts`).
pub const CHROME_EXTENSION_ID: &str = "nfgbnobdcphlcjklfcppfmeamfdlbmek";

/// The extension's ID in Firefox (`browser_specific_settings`).
pub const FIREFOX_EXTENSION_ID: &str = "tabkeeper@tabkeeper";

/// The most a message to the host may hold: browsers send small ones.
const MAX_MESSAGE: u32 = 1 << 20;

/// Where `serve` listens and its token, as the host hands them on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub server: String,
    pub token: String,
}

/// tabkeeper's folder for its config file, and the files here.
fn config_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "tabkeeper").map(|d| d.config_dir().to_path_buf())
}

/// Where `serve` writes its `Connection`.
pub fn connection_path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("connection.json"))
}

/// Notes where `serve` listens, for the host. The latest `serve` started
/// wins.
pub fn write_connection(port: u16, token: &str) -> Result<()> {
    let Some(path) = connection_path() else {
        bail!("this system has no folder for tabkeeper's settings");
    };
    let connection = Connection {
        server: format!("http://127.0.0.1:{port}"),
        token: token.to_string(),
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    }
    crate::server::write_private(&path, &serde_json::to_string_pretty(&connection)?)
        .with_context(|| format!("writing {}", path.display()))
}

/// Reads one message as browsers send them: its length in 4 bytes, in the
/// computer's byte order, then that much JSON. None at the end of input.
pub fn read_message(input: &mut impl Read) -> Result<Option<serde_json::Value>> {
    let mut len = [0u8; 4];
    match input.read_exact(&mut len) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err.into()),
    }
    let len = u32::from_ne_bytes(len);
    if len > MAX_MESSAGE {
        bail!("a message of {len} bytes is too long");
    }
    let mut body = vec![0u8; len as usize];
    input.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

/// Writes one message as browsers read them.
pub fn write_message(output: &mut impl Write, message: &serde_json::Value) -> Result<()> {
    let body = serde_json::to_vec(message)?;
    output.write_all(&u32::try_from(body.len())?.to_ne_bytes())?;
    output.write_all(&body)?;
    output.flush()?;
    Ok(())
}

/// The answer to a message: the `Connection`, or why there is none.
fn answer(connection: Option<&Path>) -> serde_json::Value {
    let Some(path) = connection else {
        return serde_json::json!({ "error": "this system has no folder for tabkeeper's settings" });
    };
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Connection>(&text) {
            Ok(connection) => serde_json::to_value(connection).unwrap_or_default(),
            Err(err) => serde_json::json!({ "error": format!("{} can't be read: {err}", path.display()) }),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            serde_json::json!({ "error": "`tabkeeper serve` hasn't run yet" })
        }
        Err(err) => serde_json::json!({ "error": format!("{} can't be read: {err}", path.display()) }),
    }
}

/// `tabkeeper native-host`, as a browser runs it: answers each message on
/// standard input with the `Connection` of the latest `serve`. The browser's
/// own arguments (the extension's origin, the host's manifest) are ignored:
/// the browser lets only the extensions the manifest names reach the host.
pub fn run_host(input: &mut impl Read, output: &mut impl Write, connection: Option<&Path>) -> Result<()> {
    while read_message(input)?.is_some() {
        write_message(output, &answer(connection))?;
    }
    Ok(())
}

/// Which manifest a browser reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    Chromium,
    Firefox,
}

/// A browser to tell about the host: the folders its manifest goes in
/// (macOS, Linux), or the registry keys that point to it (Windows).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub browser: &'static str,
    pub family: Family,
    pub dirs: Vec<PathBuf>,
    /// Under HKEY_CURRENT_USER.
    pub keys: Vec<String>,
}

/// Chrome's kin: name, its folder under the OS's folder for it (macOS:
/// Application Support; Windows: Local AppData; Linux: ~/.config), and its
/// registry key on Windows.
const CHROMIUMS: [(&str, &str, &str, &str); 5] = [
    (
        "Chrome",
        "Google/Chrome",
        "google-chrome",
        r"Software\Google\Chrome",
    ),
    ("Chromium", "Chromium", "chromium", r"Software\Chromium"),
    (
        "Brave",
        "BraveSoftware/Brave-Browser",
        "BraveSoftware/Brave-Browser",
        r"Software\BraveSoftware\Brave-Browser",
    ),
    (
        "Edge",
        "Microsoft Edge",
        "microsoft-edge",
        r"Software\Microsoft\Edge",
    ),
    ("Vivaldi", "Vivaldi", "vivaldi", r"Software\Vivaldi"),
];

/// The browsers installed for this user, as their folders show.
///
/// Brave on macOS reads hosts from Chrome's folder, not its own (tried with
/// Brave 1.x in 2026), so Brave is told in both places on every system.
pub fn targets() -> Vec<Target> {
    let Some(base) = directories::BaseDirs::new() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let chrome = &CHROMIUMS[0];
    for entry in &CHROMIUMS {
        let (browser, mac, linux, _) = *entry;
        let mut also = vec![*entry];
        if browser == "Brave" {
            also.push(*chrome);
        }
        let target = if cfg!(target_os = "macos") {
            let support = base.data_dir();
            support.join(mac).is_dir().then(|| Target {
                browser,
                family: Family::Chromium,
                dirs: also
                    .iter()
                    .map(|e| support.join(e.1).join("NativeMessagingHosts"))
                    .collect(),
                keys: Vec::new(),
            })
        } else if cfg!(windows) {
            // Windows names Edge's folder Microsoft\Edge.
            let folder = if browser == "Edge" { "Microsoft/Edge" } else { mac };
            base.data_local_dir().join(folder).is_dir().then(|| Target {
                browser,
                family: Family::Chromium,
                dirs: Vec::new(),
                keys: also
                    .iter()
                    .map(|e| format!(r"{}\NativeMessagingHosts\{HOST_NAME}", e.3))
                    .collect(),
            })
        } else {
            let config = base.config_dir();
            config.join(linux).is_dir().then(|| Target {
                browser,
                family: Family::Chromium,
                dirs: also
                    .iter()
                    .map(|e| config.join(e.2).join("NativeMessagingHosts"))
                    .collect(),
                keys: Vec::new(),
            })
        };
        out.extend(target);
    }
    let home = base.home_dir();
    let firefox = if cfg!(target_os = "macos") {
        let support = base.data_dir();
        support.join("Firefox").is_dir().then(|| Target {
            browser: "Firefox",
            family: Family::Firefox,
            dirs: vec![support.join("Mozilla/NativeMessagingHosts")],
            keys: Vec::new(),
        })
    } else if cfg!(windows) {
        base.data_dir().join("Mozilla/Firefox").is_dir().then(|| Target {
            browser: "Firefox",
            family: Family::Firefox,
            dirs: Vec::new(),
            keys: vec![format!(r"Software\Mozilla\NativeMessagingHosts\{HOST_NAME}")],
        })
    } else {
        home.join(".mozilla/firefox").is_dir().then(|| Target {
            browser: "Firefox",
            family: Family::Firefox,
            dirs: vec![home.join(".mozilla/native-messaging-hosts")],
            keys: Vec::new(),
        })
    };
    out.extend(firefox);
    out
}

/// A browser's manifest for the host at `path`.
pub fn manifest(family: Family, path: &Path) -> serde_json::Value {
    let mut manifest = serde_json::json!({
        "name": HOST_NAME,
        "description": "Tells the tabkeeper extension where tabkeeper serve listens",
        "path": path,
        "type": "stdio",
    });
    match family {
        Family::Chromium => {
            manifest["allowed_origins"] =
                serde_json::json!([format!("chrome-extension://{CHROME_EXTENSION_ID}/")]);
        }
        Family::Firefox => manifest["allowed_extensions"] = serde_json::json!([FIREFOX_EXTENSION_ID]),
    }
    manifest
}

/// What the browser runs: a script that runs `tabkeeper native-host` (a
/// manifest names a program, not its arguments).
pub fn launcher(exe: &Path) -> String {
    if cfg!(windows) {
        format!("@echo off\r\n\"{}\" native-host %*\r\n", exe.display())
    } else {
        // In single quotes, a single quote is written '\''.
        let quoted = exe.display().to_string().replace('\'', r"'\''");
        format!("#!/bin/sh\nexec '{quoted}' native-host \"$@\"\n")
    }
}

/// Writes the launcher next to the config file, and tells each browser in
/// `targets` about it. Returns the browsers told.
pub fn connect(targets: &[Target]) -> Result<Vec<String>> {
    let Some(dir) = config_dir() else {
        bail!("this system has no folder for tabkeeper's settings");
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    let exe = std::env::current_exe().context("finding this program")?;
    let launcher_path = dir.join(if cfg!(windows) {
        "native-host.bat"
    } else {
        "native-host"
    });
    std::fs::write(&launcher_path, launcher(&exe))
        .with_context(|| format!("writing {}", launcher_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&launcher_path, std::fs::Permissions::from_mode(0o755))?;
    }
    let mut told = Vec::new();
    for target in targets {
        let text = serde_json::to_string_pretty(&manifest(target.family, &launcher_path))?;
        for manifests in &target.dirs {
            std::fs::create_dir_all(manifests)
                .with_context(|| format!("creating {}", manifests.display()))?;
            let path = manifests.join(format!("{HOST_NAME}.json"));
            std::fs::write(&path, &text).with_context(|| format!("writing {}", path.display()))?;
        }
        for key in &target.keys {
            // On Windows the manifest stays with tabkeeper's files, and the
            // registry points to it.
            let name = match target.family {
                Family::Chromium => "native-host-chromium.json",
                Family::Firefox => "native-host-firefox.json",
            };
            let path = dir.join(name);
            std::fs::write(&path, &text).with_context(|| format!("writing {}", path.display()))?;
            let status = std::process::Command::new("reg")
                .args(["add", &format!(r"HKCU\{key}"), "/ve", "/t", "REG_SZ", "/d"])
                .arg(&path)
                .arg("/f")
                .stdout(std::process::Stdio::null())
                .status()
                .context("running reg")?;
            if !status.success() {
                bail!("reg couldn't add HKCU\\{key}");
            }
        }
        told.push(target.browser.to_string());
    }
    Ok(told)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn framed(json: &str) -> Vec<u8> {
        let mut out = (json.len() as u32).to_ne_bytes().to_vec();
        out.extend_from_slice(json.as_bytes());
        out
    }

    #[test]
    fn answers_each_message_with_the_latest_connection() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("connection.json");
        let mut input = [framed(r#"{"type":"connection"}"#), framed("{}")].concat();
        let mut output = Vec::new();
        run_host(&mut input.as_slice(), &mut output, Some(&path)).unwrap();
        let mut answers = output.as_slice();
        assert_eq!(
            read_message(&mut answers).unwrap().unwrap(),
            serde_json::json!({"error": "`tabkeeper serve` hasn't run yet"})
        );
        assert!(read_message(&mut answers).unwrap().is_some());
        assert!(read_message(&mut answers).unwrap().is_none());

        let connection = Connection {
            server: "http://127.0.0.1:7343".into(),
            token: "secret".into(),
        };
        std::fs::write(&path, serde_json::to_string(&connection).unwrap()).unwrap();
        input = framed("{}");
        output.clear();
        run_host(&mut input.as_slice(), &mut output, Some(&path)).unwrap();
        assert_eq!(
            read_message(&mut output.as_slice()).unwrap().unwrap(),
            serde_json::json!({"server": "http://127.0.0.1:7343", "token": "secret"})
        );
    }

    #[test]
    fn refuses_a_message_too_long_to_be_one() {
        let input = (MAX_MESSAGE + 1).to_ne_bytes();
        assert!(read_message(&mut input.as_slice()).is_err());
    }

    #[test]
    fn manifests_let_only_the_tabkeeper_extension_in() {
        let path = Path::new("/x/native-host");
        let chromium = manifest(Family::Chromium, path);
        assert_eq!(chromium["name"], "tabkeeper");
        assert_eq!(chromium["path"], "/x/native-host");
        assert_eq!(
            chromium["allowed_origins"],
            serde_json::json!(["chrome-extension://nfgbnobdcphlcjklfcppfmeamfdlbmek/"])
        );
        assert_eq!(
            manifest(Family::Firefox, path)["allowed_extensions"],
            serde_json::json!(["tabkeeper@tabkeeper"])
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_runs_this_program_whatever_its_path() {
        assert_eq!(
            launcher(Path::new("/opt/it's here/tabkeeper")),
            "#!/bin/sh\nexec '/opt/it'\\''s here/tabkeeper' native-host \"$@\"\n"
        );
    }
}
