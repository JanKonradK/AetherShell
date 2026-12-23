//! Web apps: browser windows that hold one site, opened by an `--app=https://…` shortcut or as an
//! installed site.
//!
//! Chromium browsers tag such a window with its own AppUserModelID,
//! `{browser}[.{install id}].{app name}[.UserData.{profile}]`. The app name is `{host}_{path}` for
//! an `--app=` window and `_crx_{id}` for an installed site; it is the `id` used here.

/// App name inside a browser window's AppUserModelID; `None` for an ordinary browser window.
pub fn id_of(aumid: &str) -> Option<&str> {
    if aumid.contains(['!', '\\']) {
        return None;
    }
    if let Some(at) = aumid.find("._crx_") {
        return Some(without_profile(&aumid[at + 1..]));
    }
    let slash = aumid.find("_/")?;
    let mut at = aumid.find('.')? + 1;
    let install = aumid.get(at..slash)?.split('.').next()?;
    // A browser installed for one user adds a 26-character id to its own name.
    if install.len() == 26 && install.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit()) {
        at += install.len() + 1;
    }
    (at < slash).then(|| without_profile(&aumid[at..]))
}

fn is_profile(s: &str) -> bool {
    s == "Default" || s.strip_prefix("Profile").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Drops a trailing `.{user data folder}.{profile}`.
fn without_profile(s: &str) -> &str {
    let mut tail = s.rsplitn(3, '.');
    match (tail.next(), tail.next(), tail.next()) {
        (Some(profile), Some(_), Some(id)) if is_profile(profile) && !id.is_empty() => id,
        _ => s,
    }
}

/// Browser profile folder of an app window in the browser's usual data folder, when it is not the
/// first one (`Profile 2`).
pub fn profile_of(aumid: &str) -> Option<String> {
    let mut tail = aumid.rsplitn(3, '.');
    let (profile, data) = (tail.next()?, tail.next()?);
    (data == "UserData" && is_profile(profile) && profile != "Default").then(|| format!("Profile {}", &profile["Profile".len()..]))
}

/// Id that `args` of a browser shortcut open: `--app=https://…` or `--app-id=…`.
pub fn id_from_args(args: &str) -> Option<String> {
    let value = |flag: &str| {
        let at = args.find(flag)? + flag.len();
        let v = args[at..].trim_start_matches('"');
        let v = v.split(['"', ' ']).next().unwrap_or(v);
        (!v.is_empty()).then_some(v)
    };
    if let Some(id) = value("--app-id=") {
        return Some(format!("_crx_{id}"));
    }
    let url = value("--app=")?;
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
        return None;
    }
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.rsplit('@').next().unwrap_or(host).split(':').next().unwrap_or(host);
    (!host.is_empty()).then(|| format!("{}_/{path}", host.to_ascii_lowercase()))
}

/// Whether `host` is this PC or a bare address, which has no site name and usually no `https`.
fn is_local(host: &str) -> bool {
    host == "localhost" || (!host.is_empty() && host.bytes().all(|b| b.is_ascii_digit() || b == b'.'))
}

/// Command line that opens web app `id` with browser `exe`, for the profile `aumid` names.
pub fn command(exe: &str, id: &str, aumid: &str) -> Option<String> {
    let app = if let Some(crx) = id.strip_prefix("_crx_") {
        format!("--app-id={crx}")
    } else {
        let (host, path) = id.split_once("_/")?;
        format!("--app={}://{host}/{path}", if is_local(host) { "http" } else { "https" })
    };
    if exe.is_empty() || exe.contains('"') || app.contains(['"', ' ']) {
        return None;
    }
    let profile = profile_of(aumid).map(|p| format!("--profile-directory=\"{p}\" ")).unwrap_or_default();
    Some(format!("\"{exe}\" {profile}{app}"))
}

/// Splits a quoted command line into program and arguments; `None` for a plain path.
pub fn split_command(s: &str) -> Option<(String, String)> {
    let (exe, args) = s.trim().strip_prefix('"')?.split_once('"')?;
    Some((exe.to_string(), args.trim().to_string()))
}

/// Name of the site behind `id`: `discord.com` is Discord and `mail.proton.me` is Proton Mail.
/// `None` for an installed site, which names itself.
pub fn site_name(id: &str) -> Option<String> {
    let host = id.split_once("_/")?.0;
    if is_local(host) {
        return Some(host.to_string());
    }
    let mut parts: Vec<&str> = host.split('.').filter(|p| !p.is_empty()).collect();
    let country = parts.last().is_some_and(|t| t.len() == 2);
    if parts.len() > 1 {
        parts.pop();
    }
    if country && parts.len() > 1 && matches!(parts.last(), Some(&("co" | "com" | "org" | "net" | "ac" | "gov" | "edu"))) {
        parts.pop();
    }
    let site = named(parts.pop()?);
    let section = parts.into_iter().rev().find(|p| !matches!(*p, "www" | "app" | "web" | "m" | "my" | "go" | "open" | "beta"));
    Some(section.map_or_else(|| site.clone(), |s| format!("{site} {}", named(s))))
}

fn named(label: &str) -> String {
    match label {
        "youtube" => "YouTube".into(),
        "github" => "GitHub".into(),
        "chatgpt" => "ChatGPT".into(),
        "whatsapp" => "WhatsApp".into(),
        "linkedin" => "LinkedIn".into(),
        _ => {
            let mut c = label.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_windows_are_told_apart_from_the_browser() {
        for (aumid, id) in [
            ("Aside.discord.com_/app", Some("discord.com_/app")),
            // Another data folder, as seen on a real window.
            ("Aside.discord.com_/app.prof.Default", Some("discord.com_/app")),
            ("Chrome.UserData.Profile1", None),
            ("Chrome.mail.proton.me_/.UserData.Profile2", Some("mail.proton.me_/")),
            ("Helium.RTH4RU5JYDO7NRHFCAL5WULZLQ.docs.example.com_/a.b/index.html", Some("docs.example.com_/a.b/index.html")),
            ("Chrome._crx_fjdhphbdlfjogobdofoaagnlnkoibdge.UserData.Profile1", Some("_crx_fjdhphbdlfjogobdofoaagnlnkoibdge")),
            ("Chrome._crx_fjdhphbdlfjogobdofoaagnlnkoibdge", Some("_crx_fjdhphbdlfjogobdofoaagnlnkoibdge")),
            ("Aside", None),
            ("Helium.RTH4RU5JYDO7NRHFCAL5WULZLQ", None),
            ("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App", None),
            ("", None),
        ] {
            assert_eq!(id_of(aumid), id, "{aumid}");
        }
        assert_eq!(profile_of("Chrome.mail.proton.me_/.UserData.Profile2").as_deref(), Some("Profile 2"));
        assert_eq!(profile_of("Aside.discord.com_/app.prof.Default"), None);
        assert_eq!(profile_of("Aside.discord.com_/app"), None);
    }

    #[test]
    fn a_shortcut_names_the_window_it_opens() {
        for (args, id) in [
            ("--app=https://discord.com/app", Some("discord.com_/app")),
            (r#"--profile-directory="Profile 1" --app="https://Mail.Proton.me""#, Some("mail.proton.me_/")),
            ("--app=http://localhost:3000/x?y=1#z", Some("localhost_/x")),
            ("--profile-directory=Default --app-id=abcdef", Some("_crx_abcdef")),
            ("--source-shortcut-location=start-menu", None),
            ("--app=notes.txt", None),
            ("", None),
        ] {
            assert_eq!(id_from_args(args).as_deref(), id, "{args}");
        }
    }

    #[test]
    fn a_window_can_be_opened_again() {
        let exe = r"C:\Program Files\Web\web.exe";
        let c = command(exe, "discord.com_/app", "Web.discord.com_/app.UserData.Profile3").unwrap();
        assert_eq!(c, r#""C:\Program Files\Web\web.exe" --profile-directory="Profile 3" --app=https://discord.com/app"#);
        let (program, args) = split_command(&c).unwrap();
        assert_eq!(program, exe);
        assert_eq!(id_from_args(&args).as_deref(), Some("discord.com_/app"), "round trip");
        assert_eq!(command(exe, "localhost_/", "").unwrap(), r#""C:\Program Files\Web\web.exe" --app=http://localhost/"#);
        assert!(command(exe, "_crx_ab", "").unwrap().ends_with("--app-id=ab"));
        assert_eq!(command("", "discord.com_/app", ""), None);
        assert_eq!(split_command(exe), None);
    }

    #[test]
    fn sites_are_named_like_apps() {
        for (id, name) in [
            ("discord.com_/app", "Discord"),
            ("mail.proton.me_/", "Proton Mail"),
            ("www.youtube.com_/", "YouTube"),
            ("app.slack.com_/client", "Slack"),
            ("calendar.google.com_/", "Google Calendar"),
            ("news.bbc.co.uk_/", "Bbc News"),
            ("localhost_/", "localhost"),
            ("192.168.1.4_/", "192.168.1.4"),
        ] {
            assert_eq!(site_name(id).as_deref(), Some(name), "{id}");
        }
        assert_eq!(site_name("_crx_ab"), None);
    }
}
