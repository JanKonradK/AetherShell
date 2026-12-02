//! Game profile matching.

use aether_types::ObsGameProfile;

fn exe_stem(path: &str) -> String {
    let name = path
        .trim()
        .trim_matches('"')
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or_default()
        .to_lowercase();
    name.strip_suffix(".exe").unwrap_or(&name).to_string()
}

/// First profile whose `process_name` equals the executable's file name, ignoring case, any
/// directory part and the `.exe` suffix. Profiles with an empty `process_name` never match.
pub fn match_game_profile<'a>(
    profiles: &'a [ObsGameProfile],
    exe: Option<&str>,
) -> Option<&'a ObsGameProfile> {
    let exe = exe_stem(exe?);
    if exe.is_empty() {
        return None;
    }
    profiles.iter().find(|p| exe_stem(&p.process_name) == exe)
}

/// Default profiles plus an explicit per-game profile (defaults are generic since v5).
#[cfg(test)]
pub(crate) fn test_profiles() -> Vec<aether_types::ObsGameProfile> {
    let mut profiles = aether_types::ObsConfig::default().game_profiles;
    profiles.insert(
        0,
        aether_types::ObsGameProfile {
            name: "Genshin Impact Replay".into(),
            process_name: "GenshinImpact.exe".into(),
            obs_profile: "Genshin_Replay".into(),
            obs_collection: "Genshin_Replay".into(),
            obs_scene: "Genshin".into(),
            auto_replay_buffer: true,
            ..Default::default()
        },
    );
    profiles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_by_file_name() {
        let profiles = test_profiles();
        let name = |exe| match_game_profile(&profiles, exe).map(|p| p.name.as_str());
        let genshin = Some("Genshin Impact Replay");
        assert_eq!(name(Some("GenshinImpact.exe")), genshin);
        assert_eq!(name(Some(r"D:\Games\GENSHINIMPACT.EXE")), genshin);
        assert_eq!(name(Some("d:/games/genshinimpact")), genshin);
        assert_eq!(name(Some("NotGenshinImpact.exe")), None);
        // The empty-process default profile must not swallow unrelated apps.
        assert_eq!(name(Some("explorer.exe")), None);
        assert_eq!(name(Some("")), None);
        assert_eq!(name(Some(".exe")), None);
        assert_eq!(name(None), None);
    }
}
