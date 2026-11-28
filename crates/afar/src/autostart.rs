use std::{
    collections::{BTreeMap, HashSet},
    ffi::{OsStr, OsString},
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::Arc,
};

const ENV_PROGRAM: &str = "/usr/bin/env";

/// Discover enabled XDG autostart commands in deterministic filename order.
pub(crate) fn discover() -> Vec<Arc<[String]>> {
    let dirs = autostart_dirs();
    let xdg_current_desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let mut desktops = vec!["Afar"];
    for entry in xdg_current_desktop
        .split(':')
        .filter(|value| !value.is_empty())
    {
        if !desktops.contains(&entry) {
            desktops.push(entry);
        }
    }
    discover_in(&dirs, &desktops, std::env::var_os("PATH").as_deref())
}

fn autostart_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let user_config = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
                .map(|home| home.join(".config"))
        });
    if let Some(dir) = user_config {
        dirs.push(dir.join("autostart"));
    }

    let system_dirs = std::env::var_os("XDG_CONFIG_DIRS")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| OsString::from("/etc/xdg"));
    for dir in std::env::split_paths(&system_dirs) {
        if dir.is_absolute() {
            let candidate = dir.join("autostart");
            if !dirs.contains(&candidate) {
                dirs.push(candidate);
            }
        }
    }
    dirs
}

pub(crate) fn discover_in(
    dirs: &[PathBuf],
    current_desktops: &[&str],
    path_env: Option<&OsStr>,
) -> Vec<Arc<[String]>> {
    let mut shadowed = HashSet::<OsString>::new();
    let mut selected = BTreeMap::<OsString, PathBuf>::new();

    for dir in dirs {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                log::warn!("Cannot read autostart directory {}: {error}", dir.display());
                continue;
            }
        };
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => {
                    log::debug!(
                        "Skipping unreadable autostart entry in {}: {error}",
                        dir.display()
                    );
                    continue;
                }
            };
            let name = entry.file_name();
            if Path::new(&name).extension() != Some(OsStr::new("desktop")) {
                continue;
            }
            if !shadowed.insert(name.clone()) {
                continue;
            }
            let path = entry.path();
            if path.is_file() {
                selected.insert(name, path);
            }
        }
    }

    let mut commands = Vec::new();
    for path in selected.values() {
        match parse_desktop_file(path, current_desktops, path_env) {
            Ok(Some(argv)) => commands.push(argv),
            Ok(None) => {}
            Err(reason) => {
                log::warn!(
                    "Ignoring autostart entry {}: {reason}",
                    path.display()
                );
            }
        }
    }
    commands
}

#[derive(Default)]
struct DesktopEntry {
    entry_type: Option<String>,
    name: Option<String>,
    icon: Option<String>,
    exec: Option<String>,
    try_exec: Option<String>,
    path: Option<String>,
    hidden: bool,
    terminal: bool,
    gnome_enabled: Option<bool>,
    only_show_in: Vec<String>,
    not_show_in: Vec<String>,
}

fn parse_desktop_file(
    path: &Path,
    current_desktops: &[&str],
    path_env: Option<&OsStr>,
) -> Result<Option<Arc<[String]>>, String> {
    let content = fs::read_to_string(path).map_err(|error| error.to_string())?;
    let mut in_group = false;
    let mut seen_group = false;
    let mut entry = DesktopEntry::default();

    for raw_line in content.lines() {
        let line = raw_line.trim_end_matches('\r');
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_group {
                break;
            }
            if trimmed == "[Desktop Entry]" {
                in_group = true;
                seen_group = true;
            }
            continue;
        }
        if !in_group {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        // Localized keys (e.g. Name[zh_CN]) are ignored for autostart execution.
        if key.contains('[') {
            continue;
        }
        let value = value.trim_start();
        match key {
            "Type" => entry.entry_type = Some(unescape_desktop_string(value)),
            "Name" => entry.name = Some(unescape_desktop_string(value)),
            "Icon" => entry.icon = Some(unescape_desktop_string(value)),
            "Exec" => entry.exec = Some(value.to_owned()),
            "TryExec" => entry.try_exec = Some(unescape_desktop_string(value)),
            "Path" => entry.path = Some(unescape_desktop_string(value)),
            "Hidden" => entry.hidden = parse_bool(value),
            "Terminal" => entry.terminal = parse_bool(value),
            "X-GNOME-Autostart-enabled" => entry.gnome_enabled = Some(parse_bool(value)),
            "OnlyShowIn" => entry.only_show_in = parse_list(value),
            "NotShowIn" => entry.not_show_in = parse_list(value),
            _ => {}
        }
    }

    if !seen_group {
        return Err("missing [Desktop Entry] group".into());
    }
    if entry.entry_type.as_deref().is_some_and(|t| t != "Application") {
        return Ok(None);
    }
    if entry.hidden || entry.gnome_enabled == Some(false) || entry.terminal {
        return Ok(None);
    }
    if !entry.only_show_in.is_empty()
        && !entry
            .only_show_in
            .iter()
            .any(|desktop| current_desktops.contains(&desktop.as_str()))
    {
        return Ok(None);
    }
    if entry
        .not_show_in
        .iter()
        .any(|desktop| current_desktops.contains(&desktop.as_str()))
    {
        return Ok(None);
    }
    if let Some(try_exec) = entry.try_exec.as_deref().filter(|value| !value.is_empty())
        && !command_executable(try_exec, path_env)
    {
        return Ok(None);
    }

    let Some(raw_exec) = entry.exec.as_deref().filter(|value| !value.trim().is_empty()) else {
        return Ok(None);
    };
    let mut argv = parse_exec(
        raw_exec,
        entry.icon.as_deref(),
        entry.name.as_deref(),
        path,
    )?;
    if argv.is_empty() {
        return Ok(None);
    }
    if let Some(workdir) = entry.path.as_deref().filter(|value| !value.is_empty()) {
        if Path::new(workdir).is_dir() && is_executable_file(Path::new(ENV_PROGRAM)) {
            let mut wrapped = Vec::with_capacity(argv.len() + 4);
            wrapped.push(ENV_PROGRAM.to_owned());
            wrapped.push("--chdir".to_owned());
            wrapped.push(workdir.to_owned());
            wrapped.push("--".to_owned());
            wrapped.extend(argv);
            argv = wrapped;
        } else {
            log::debug!(
                "Skipping invalid autostart working directory {workdir:?} for {}",
                path.display()
            );
        }
    }
    afar_control::validate_spawn(&argv)?;
    Ok(Some(argv.into()))
}

fn parse_bool(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("true") || value.trim() == "1"
}

fn unescape_desktop_string(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.push(ch);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

fn parse_list(input: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut current = String::new();
    let mut chars = input.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(';') => current.push(';'),
                Some('s') => current.push(' '),
                Some('n') => current.push('\n'),
                Some('t') => current.push('\t'),
                Some('r') => current.push('\r'),
                Some('\\') => current.push('\\'),
                Some(other) => current.push(other),
                None => break,
            }
        } else if ch == ';' {
            if !current.is_empty() {
                items.push(std::mem::take(&mut current));
            }
        } else {
            current.push(ch);
        }
    }
    if !current.is_empty() {
        items.push(current);
    }
    items
}

fn command_executable(program: &str, path_env: Option<&OsStr>) -> bool {
    let path = Path::new(program);
    if program.contains('/') {
        return is_executable_file(path);
    }
    let Some(path_env) = path_env else {
        return false;
    };
    std::env::split_paths(path_env).any(|dir| !dir.as_os_str().is_empty() && is_executable_file(&dir.join(path)))
}

fn is_executable_file(path: &Path) -> bool {
    fs::metadata(path)
        .map(|metadata| metadata.is_file() && (metadata.permissions().mode() & 0o111 != 0))
        .unwrap_or(false)
}

struct ExecToken {
    text: String,
    quoted: bool,
}

fn tokenize_exec(raw: &str) -> Result<Vec<ExecToken>, String> {
    let unescaped = unescape_desktop_string(raw);
    let mut tokens = Vec::new();
    let mut chars = unescaped.chars().peekable();

    while let Some(&ch) = chars.peek() {
        if ch == ' ' || ch == '\t' {
            chars.next();
            continue;
        }
        let mut token = String::new();
        let mut quoted = false;
        while let Some(&ch) = chars.peek() {
            if ch == ' ' || ch == '\t' {
                break;
            }
            if ch == '"' {
                quoted = true;
                chars.next();
                let mut closed = false;
                while let Some(inner) = chars.next() {
                    if inner == '"' {
                        closed = true;
                        break;
                    }
                    if inner == '\\' {
                        match chars.peek().copied() {
                            Some(escaped @ ('"' | '`' | '$' | '\\')) => {
                                token.push(escaped);
                                chars.next();
                            }
                            _ => token.push('\\'),
                        }
                    } else {
                        token.push(inner);
                    }
                }
                if !closed {
                    return Err("unclosed quote in Exec".into());
                }
            } else {
                chars.next();
                token.push(ch);
            }
        }
        tokens.push(ExecToken {
            text: token,
            quoted,
        });
    }
    Ok(tokens)
}

fn parse_exec(
    raw: &str,
    icon: Option<&str>,
    name: Option<&str>,
    desktop_path: &Path,
) -> Result<Vec<String>, String> {
    let tokens = tokenize_exec(raw)?;
    let mut argv = Vec::new();
    let desktop_location = desktop_path.to_string_lossy();

    for token in tokens {
        if !token.quoted && token.text == "%i" {
            if let Some(icon) = icon.filter(|value| !value.is_empty()) {
                argv.push("--icon".to_owned());
                argv.push(icon.to_owned());
            }
            continue;
        }
        let mut expanded = String::new();
        let mut dropped_only_field_code = false;
        let mut has_literal_or_value = token.quoted;
        let mut chars = token.text.chars();
        while let Some(ch) = chars.next() {
            if ch != '%' {
                has_literal_or_value = true;
                expanded.push(ch);
                continue;
            }
            match chars.next() {
                Some('%') => {
                    has_literal_or_value = true;
                    expanded.push('%');
                }
                Some('c') => {
                    if let Some(name) = name {
                        expanded.push_str(name);
                    }
                    has_literal_or_value = true;
                }
                Some('k') => {
                    expanded.push_str(&desktop_location);
                    has_literal_or_value = true;
                }
                Some('i') => {
                    if let Some(icon) = icon.filter(|value| !value.is_empty()) {
                        expanded.push_str(icon);
                        has_literal_or_value = true;
                    } else {
                        dropped_only_field_code = true;
                    }
                }
                Some('f' | 'F' | 'u' | 'U' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {
                    dropped_only_field_code = true;
                }
                Some(other) => {
                    has_literal_or_value = true;
                    expanded.push('%');
                    expanded.push(other);
                }
                None => {
                    has_literal_or_value = true;
                    expanded.push('%');
                }
            }
        }
        if expanded.is_empty() && dropped_only_field_code && !has_literal_or_value {
            continue;
        }
        argv.push(expanded);
    }
    Ok(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_entry(dir: &Path, filename: &str, body: &str) -> PathBuf {
        let path = dir.join(filename);
        fs::write(&path, body).unwrap();
        path
    }

    fn make_executable(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    #[test]
    fn higher_priority_files_and_hidden_entries_shadow_lower_directories() {
        let root = tempfile::tempdir().unwrap();
        let user_dir = root.path().join("user");
        let sys_dir = root.path().join("system");
        fs::create_dir_all(&user_dir).unwrap();
        fs::create_dir_all(&sys_dir).unwrap();

        write_entry(
            &sys_dir,
            "masked.desktop",
            "[Desktop Entry]\nType=Application\nExec=/usr/bin/should-not-run\n",
        );
        write_entry(
            &user_dir,
            "masked.desktop",
            "[Desktop Entry]\nType=Application\nHidden=true\nExec=/usr/bin/still-hidden\n",
        );
        write_entry(
            &sys_dir,
            "overridden.desktop",
            "[Desktop Entry]\nType=Application\nExec=/usr/bin/old\n",
        );
        write_entry(
            &user_dir,
            "overridden.desktop",
            "[Desktop Entry]\nType=Application\nExec=/usr/bin/new --flag\n",
        );
        write_entry(
            &sys_dir,
            "nodisplay.desktop",
            "[Desktop Entry]\nType=Application\nNoDisplay=true\nExec=/usr/bin/background-agent\n",
        );

        let commands = discover_in(&[user_dir, sys_dir], &["Afar"], None);
        assert_eq!(
            commands,
            vec![
                Arc::from(["/usr/bin/background-agent".into()]),
                Arc::from(["/usr/bin/new".into(), "--flag".into()]),
            ]
        );
    }

    #[test]
    fn respects_only_show_in_not_show_in_gnome_toggle_terminal_type_and_try_exec() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("autostart");
        let bin_dir = root.path().join("bin");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();

        let runnable = make_executable(&bin_dir, "good-app");
        let non_exec = bin_dir.join("not-executable");
        fs::write(&non_exec, b"data").unwrap();
        fs::set_permissions(&non_exec, fs::Permissions::from_mode(0o644)).unwrap();

        write_entry(
            &dir,
            "01-afar-only.desktop",
            "[Desktop Entry]\nType=Application\nOnlyShowIn=GNOME;Afar;\nExec=one\n",
        );
        write_entry(
            &dir,
            "02-kde-only.desktop",
            "[Desktop Entry]\nType=Application\nOnlyShowIn=KDE;\nExec=two\n",
        );
        write_entry(
            &dir,
            "03-not-afar.desktop",
            "[Desktop Entry]\nType=Application\nNotShowIn=KDE;Afar;\nExec=three\n",
        );
        write_entry(
            &dir,
            "04-gnome-disabled.desktop",
            "[Desktop Entry]\nType=Application\nX-GNOME-Autostart-enabled=false\nExec=four\n",
        );
        write_entry(
            &dir,
            "05-terminal.desktop",
            "[Desktop Entry]\nType=Application\nTerminal=true\nExec=five\n",
        );
        write_entry(
            &dir,
            "06-link.desktop",
            "[Desktop Entry]\nType=Link\nURL=https://example.com\nExec=six\n",
        );
        write_entry(
            &dir,
            "07-try-path-ok.desktop",
            "[Desktop Entry]\nType=Application\nTryExec=good-app\nExec=seven\n",
        );
        write_entry(
            &dir,
            "08-try-abs-ok.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nTryExec={}\nExec=eight\n",
                runnable.display()
            ),
        );
        write_entry(
            &dir,
            "09-try-non-exec.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nTryExec={}\nExec=nine\n",
                non_exec.display()
            ),
        );
        write_entry(
            &dir,
            "10-try-missing.desktop",
            "[Desktop Entry]\nType=Application\nTryExec=no-such-binary\nExec=ten\n",
        );

        let commands = discover_in(&[dir], &["Afar"], Some(bin_dir.as_os_str()));
        assert_eq!(
            commands,
            vec![
                Arc::from(["one".into()]),
                Arc::from(["seven".into()]),
                Arc::from(["eight".into()]),
            ]
        );
    }

    #[test]
    fn expands_exec_quoting_field_codes_and_working_directory() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("autostart");
        let workdir = root.path().join("work");
        fs::create_dir_all(&dir).unwrap();
        fs::create_dir_all(&workdir).unwrap();

        let desktop_path = write_entry(
            &dir,
            "01-app.desktop",
            &format!(
                "[Desktop Entry]\nType=Application\nName=Sample App\nIcon=sample-icon\nPath={}\nExec=\"/opt/My App/bin\" --title=\"Hi \\\"User\\\"\" %i --name %c --file %k --pct 100%% %U %f\n",
                workdir.display()
            ),
        );
        write_entry(
            &dir,
            "02-empty-icon.desktop",
            "[Desktop Entry]\nType=Application\nExec=plain-app %i %F \"\"\n",
        );
        write_entry(
            &dir,
            "03-bad-quotes.desktop",
            "[Desktop Entry]\nType=Application\nExec=\"unclosed\n",
        );

        let commands = discover_in(&[dir], &["Afar"], None);
        let expected_first: Vec<String> = vec![
            ENV_PROGRAM.into(),
            "--chdir".into(),
            workdir.to_string_lossy().into_owned(),
            "--".into(),
            "/opt/My App/bin".into(),
            "--title=Hi \"User\"".into(),
            "--icon".into(),
            "sample-icon".into(),
            "--name".into(),
            "Sample App".into(),
            "--file".into(),
            desktop_path.to_string_lossy().into_owned(),
            "--pct".into(),
            "100%".into(),
        ];
        assert_eq!(
            commands,
            vec![
                Arc::from(expected_first),
                Arc::from(["plain-app".into(), "".into()]),
            ]
        );
    }
}
