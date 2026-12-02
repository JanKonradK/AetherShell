//! `ObsController`: cached status polling, commands and game-profile automation.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use aether_types::{InputOverlayState, ObsConfig, ObsGameProfile, ObsOutputEvent, ObsSnapshot};
use serde_json::{json, Value};

use crate::ws::{ObsWs, WsError, REQUEST_DEADLINE};
use crate::{config_discovery, game, input_poll, launch, scripts};

const PROCESS_INTERVAL: Duration = Duration::from_secs(2);
/// WebSocket status refresh while an output (recording / stream) is active.
const STATUS_INTERVAL_ACTIVE: Duration = Duration::from_secs(1);
/// WebSocket status refresh while connected and idle.
const STATUS_INTERVAL_IDLE: Duration = Duration::from_secs(3);
const DISK_INTERVAL: Duration = Duration::from_secs(10);
const RETRY_BACKOFF: Duration = Duration::from_secs(3);
const AUTH_BACKOFF: Duration = Duration::from_secs(30);
/// Profile/collection switches reload OBS and answer late.
const SWITCH_DEADLINE: Duration = Duration::from_millis(2500);
/// Undrained controller events beyond this are dropped oldest-first.
const MAX_OUTPUT_EVENTS: usize = 256;

/// OBS Studio controller. All network work happens inside calls; there is no background thread.
pub struct ObsController {
    cfg: ObsConfig,
    ws: Option<ObsWs>,
    snap: ObsSnapshot,
    connect_error: Option<String>,
    automation_error: Option<String>,
    next_connect: Option<Instant>,
    last_process: Option<Instant>,
    last_status: Option<Instant>,
    last_disk: Option<Instant>,
    disk_profiles: Vec<String>,
    disk_collections: Vec<String>,
    disk_current_profile: String,
    active_game: Option<ObsGameProfile>,
    /// Active game's OBS setup still has to be applied once connected.
    apply_pending: bool,
    /// The running replay buffer was started by game automation.
    replay_started_here: bool,
    /// Buffered OBS output events (ReplaySaved / RecordingStopped / etc.).
    output_events: Vec<ObsOutputEvent>,
}

fn due(last: Option<Instant>, every: Duration) -> bool {
    last.is_none_or(|t| t.elapsed() >= every)
}

fn is_loopback(host: &str) -> bool {
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

fn same_game(a: Option<&ObsGameProfile>, b: Option<&ObsGameProfile>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => {
            a.name == b.name && a.process_name.eq_ignore_ascii_case(&b.process_name)
        }
        (None, None) => true,
        _ => false,
    }
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_string()
}

fn active(v: &Value) -> bool {
    v["outputActive"].as_bool().unwrap_or(false)
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(str::to_string))
        .collect()
}

/// Treat a refused request (e.g. replay buffer disabled) as "no data"; keep transport errors.
fn optional(r: Result<Value, WsError>) -> Result<Value, WsError> {
    match r {
        Err(WsError::Request { .. }) => Ok(Value::Null),
        other => other,
    }
}

fn join_errors(errors: Vec<String>) -> Result<(), String> {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

impl ObsController {
    pub fn new(cfg: ObsConfig) -> Self {
        Self {
            cfg,
            ws: None,
            snap: ObsSnapshot::default(),
            connect_error: None,
            automation_error: None,
            next_connect: None,
            last_process: None,
            last_status: None,
            last_disk: None,
            disk_profiles: Vec::new(),
            disk_collections: Vec::new(),
            disk_current_profile: String::new(),
            active_game: None,
            apply_pending: false,
            replay_started_here: false,
            output_events: Vec::new(),
        }
    }

    /// Drain pending OBS WebSocket output events captured since the last call.
    pub fn drain_output_events(&mut self) -> Vec<ObsOutputEvent> {
        std::mem::take(&mut self.output_events)
    }

    pub fn update_config(&mut self, cfg: ObsConfig) {
        let endpoint_changed = cfg.host != self.cfg.host
            || cfg.port != self.cfg.port
            || cfg.auto_read_ws_config != self.cfg.auto_read_ws_config;
        if endpoint_changed {
            self.disconnect();
            self.connect_error = None;
            self.next_connect = None;
        }
        if cfg.exe_path != self.cfg.exe_path {
            self.last_process = None;
        }
        self.cfg = cfg;
    }

    /// Scene collections found on disk (available while OBS is closed).
    pub fn scene_collections(&mut self) -> &[String] {
        self.refresh_disk();
        &self.disk_collections
    }

    /// Refresh state (internally throttled) and run game-profile transitions. Legacy entry point:
    /// checks whether OBS runs with its own (2 s throttled) process sweep.
    pub fn poll(&mut self, active_game_exe: Option<&str>) -> ObsSnapshot {
        self.poll_with_running(None, active_game_exe)
    }

    /// Like [`ObsController::poll`], with `running` supplied by the caller's process census
    /// (`Some`), so no process sweep happens here. `None` falls back to the throttled sweep.
    pub fn poll_with_running(&mut self, running: Option<bool>, active_game_exe: Option<&str>) -> ObsSnapshot {
        match running {
            Some(r) => self.snap.running = r,
            None if due(self.last_process, PROCESS_INTERVAL) => {
                self.snap.running = !launch::obs_pids(&self.cfg.exe_path).is_empty();
                self.last_process = Some(Instant::now());
            }
            None => {}
        }
        self.refresh_disk();
        self.handle_game(active_game_exe);

        if self.snap.running || !is_loopback(&self.cfg.host) {
            let may_connect = self.next_connect.is_none_or(|t| Instant::now() >= t);
            if self.ws.is_some() || may_connect {
                // The outcome is reported through `connect_error`.
                let _ = self.ensure_connected();
            }
        } else {
            self.disconnect();
            self.connect_error = None;
            self.next_connect = None;
        }

        if self.apply_pending && self.ws.is_some() {
            self.apply_pending = false;
            if let Some(profile) = self.active_game.clone() {
                self.automation_error = self.apply_profile(&profile).err();
                self.last_status = None;
            }
        }
        if self.ws.is_some() && due(self.last_status, self.status_interval()) {
            self.last_status = Some(Instant::now());
            if let Err(e) = self.refresh_status() {
                self.note_failure(&e);
            }
        }
        // Cheap and non-blocking: picks up events pushed between status refreshes.
        self.collect_events();
        self.snapshot()
    }

    /// 1 s while recording / streaming, 3 s when connected and idle.
    fn status_interval(&self) -> Duration {
        if self.snap.recording || self.snap.streaming {
            STATUS_INTERVAL_ACTIVE
        } else {
            STATUS_INTERVAL_IDLE
        }
    }

    /// Image name the caller's census should look for (`obs64.exe` by default).
    pub fn process_name(&self) -> String {
        std::path::Path::new(&self.cfg.exe_path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "obs64.exe".into())
    }

    pub fn launch_obs(
        &self,
        profile: Option<&str>,
        collection: Option<&str>,
        start_replay: bool,
    ) -> Result<(), String> {
        let args = launch::launch_args(profile, collection, start_replay);
        launch::launch(&self.cfg.exe_path, &args)
    }

    /// Ask OBS to close gracefully. OBS may prompt if an output is active.
    pub fn stop_obs(&self) -> Result<(), String> {
        launch::stop(&self.cfg.exe_path)
    }

    pub fn toggle_record(&mut self) -> Result<(), String> {
        self.command("ToggleRecord", Value::Null).map(drop)
    }

    pub fn toggle_stream(&mut self) -> Result<(), String> {
        self.command("ToggleStream", Value::Null).map(drop)
    }

    pub fn toggle_replay_buffer(&mut self) -> Result<(), String> {
        // The user now owns the buffer; automation must not stop it.
        self.replay_started_here = false;
        self.command("ToggleReplayBuffer", Value::Null).map(drop)
    }

    pub fn save_replay(&mut self) -> Result<(), String> {
        self.command("SaveReplayBuffer", Value::Null).map(drop)
    }

    pub fn switch_scene(&mut self, scene: &str) -> Result<(), String> {
        self.command("SetCurrentProgramScene", json!({ "sceneName": scene }))
            .map(drop)
    }

    pub fn set_profile(&mut self, profile: &str) -> Result<(), String> {
        self.command_within(
            "SetCurrentProfile",
            json!({ "profileName": profile }),
            SWITCH_DEADLINE,
        )
        .map(drop)
    }

    /// Flip a scene item's visibility; returns the new visibility.
    pub fn toggle_source_visibility(
        &mut self,
        scene: &str,
        source_name: &str,
    ) -> Result<bool, String> {
        let id = self.scene_item_id(scene, source_name)?;
        let item = json!({ "sceneName": scene, "sceneItemId": id });
        let state = self.command("GetSceneItemEnabled", item)?;
        let enabled = state["sceneItemEnabled"]
            .as_bool()
            .ok_or_else(|| "Unexpected GetSceneItemEnabled response".to_string())?;
        self.set_item_enabled(scene, id, !enabled)?;
        Ok(!enabled)
    }

    pub fn run_companion_script(script_path: &str) -> Result<(), String> {
        scripts::run_companion_script(script_path)
    }

    pub fn poll_input_overlay(
        prev_pos: &mut Option<(i32, i32)>,
        click_timestamps_ms: &mut Vec<u64>,
    ) -> InputOverlayState {
        input_poll::poll_input_overlay(prev_pos, click_timestamps_ms)
    }

    // --- connection -------------------------------------------------------------------------

    /// Move events captured by the socket into the controller queue and mirror them into the
    /// cached snapshot so the UI reacts before the next status poll.
    fn collect_events(&mut self) {
        let Some(ws) = self.ws.as_mut() else {
            return;
        };
        for event in ws.drain_events() {
            match &event {
                ObsOutputEvent::ReplaySaved { path } => {
                    self.snap.last_replay_saved = Some(path.clone());
                }
                ObsOutputEvent::RecordingStarted => self.snap.recording = true,
                ObsOutputEvent::RecordingStopped { .. } => self.snap.recording = false,
                ObsOutputEvent::ReplayBufferState(on) => self.snap.replay_active = *on,
            }
            if self.output_events.len() >= MAX_OUTPUT_EVENTS {
                self.output_events.remove(0);
            }
            self.output_events.push(event);
        }
    }

    fn disconnect(&mut self) {
        // Keep whatever already arrived (e.g. a ReplayBufferSaved right before OBS closed).
        self.collect_events();
        self.ws = None;
        self.last_status = None;
        // Ownership of the buffer cannot be proven across a connection gap.
        self.replay_started_here = false;
        self.snap = ObsSnapshot {
            running: self.snap.running,
            last_replay_saved: self.snap.last_replay_saved.take(),
            ..ObsSnapshot::default()
        };
    }

    fn note_failure(&mut self, e: &WsError) {
        let backoff = match e {
            WsError::Request { .. } => return,
            WsError::Transport(_) => RETRY_BACKOFF,
            WsError::Auth(_) => AUTH_BACKOFF,
        };
        self.disconnect();
        self.connect_error = Some(e.to_string());
        self.next_connect = Some(Instant::now() + backoff);
    }

    fn ensure_connected(&mut self) -> Result<&mut ObsWs, String> {
        if self.ws.as_ref().is_some_and(|w| !w.is_alive()) {
            self.disconnect();
        }
        if self.ws.is_none() {
            match self.connect() {
                Ok(ws) => {
                    self.ws = Some(ws);
                    self.connect_error = None;
                    self.next_connect = None;
                    self.last_status = None;
                }
                Err(e) => {
                    self.note_failure(&e);
                    return Err(e.to_string());
                }
            }
        }
        self.ws
            .as_mut()
            .ok_or_else(|| "OBS WebSocket not connected".to_string())
    }

    fn connect(&self) -> Result<ObsWs, WsError> {
        // The local plugin config only describes an OBS on this machine.
        let local = (self.cfg.auto_read_ws_config && is_loopback(&self.cfg.host))
            .then(config_discovery::read_ws_config)
            .flatten();
        match local {
            Some(c) if !c.server_enabled => Err(WsError::Transport(
                "OBS WebSocket server is disabled in OBS settings".into(),
            )),
            Some(c) => ObsWs::connect(&self.cfg.host, c.server_port, c.password()),
            None => ObsWs::connect(&self.cfg.host, self.cfg.port, None),
        }
    }

    fn command(&mut self, kind: &str, data: Value) -> Result<Value, String> {
        self.command_within(kind, data, REQUEST_DEADLINE)
    }

    /// Never re-sends after a transport failure: toggles are not idempotent.
    fn command_within(
        &mut self,
        kind: &str,
        data: Value,
        limit: Duration,
    ) -> Result<Value, String> {
        let result = self.ensure_connected()?.request_within(kind, data, limit);
        self.last_status = None;
        result.map_err(|e| {
            self.note_failure(&e);
            e.to_string()
        })
    }

    fn scene_item_id(&mut self, scene: &str, source: &str) -> Result<i64, String> {
        let data = json!({ "sceneName": scene, "sourceName": source });
        self.command("GetSceneItemId", data)?["sceneItemId"]
            .as_i64()
            .ok_or_else(|| "Unexpected GetSceneItemId response".to_string())
    }

    fn set_item_enabled(&mut self, scene: &str, id: i64, enabled: bool) -> Result<(), String> {
        let data = json!({ "sceneName": scene, "sceneItemId": id, "sceneItemEnabled": enabled });
        self.command("SetSceneItemEnabled", data).map(drop)
    }

    // --- status -----------------------------------------------------------------------------

    fn refresh_disk(&mut self) {
        if due(self.last_disk, DISK_INTERVAL) {
            self.last_disk = Some(Instant::now());
            self.disk_profiles = config_discovery::discover_profiles();
            self.disk_collections = config_discovery::discover_scene_collections();
            self.disk_current_profile = config_discovery::last_used_profile().unwrap_or_default();
        }
    }

    fn refresh_status(&mut self) -> Result<(), WsError> {
        let Some(ws) = self.ws.as_mut() else {
            return Ok(());
        };
        let scenes = optional(ws.request("GetSceneList", Value::Null))?;
        let profiles = optional(ws.request("GetProfileList", Value::Null))?;
        let record = optional(ws.request("GetRecordStatus", Value::Null))?;
        let stream = optional(ws.request("GetStreamStatus", Value::Null))?;
        let replay = optional(ws.request("GetReplayBufferStatus", Value::Null))?;
        if active(&replay) {
            let last = optional(ws.request("GetLastReplayBufferReplay", Value::Null))?;
            if let Some(p) = last["savedReplayPath"].as_str().filter(|p| !p.is_empty()) {
                self.snap.last_replay_saved = Some(p.to_string());
            }
        }
        if self.snap.replay_active && !active(&replay) {
            // Stopped elsewhere; a later restart is not ours to stop.
            self.replay_started_here = false;
        }
        let s = &mut self.snap;
        s.current_scene = text(&scenes["currentProgramSceneName"]);
        // obs-websocket lists scenes bottom-up relative to the OBS UI.
        s.scenes = scenes["scenes"]
            .as_array()
            .into_iter()
            .flatten()
            .rev()
            .map(|v| text(&v["sceneName"]))
            .collect();
        s.current_profile = text(&profiles["currentProfileName"]);
        s.profiles = strings(&profiles["profiles"]);
        s.recording = active(&record);
        s.record_timecode = text(&record["outputTimecode"]);
        s.streaming = active(&stream);
        s.replay_active = active(&replay);
        // Events that arrived during these requests are newer than the polled state.
        self.collect_events();
        Ok(())
    }

    fn snapshot(&self) -> ObsSnapshot {
        let mut s = self.snap.clone();
        s.ws_connected = self.ws.is_some();
        s.ws_error = self
            .connect_error
            .clone()
            .or_else(|| self.automation_error.clone());
        if s.profiles.is_empty() {
            s.profiles.clone_from(&self.disk_profiles);
        }
        if s.current_profile.is_empty() {
            s.current_profile.clone_from(&self.disk_current_profile);
        }
        s.active_game_profile = self.active_game.as_ref().map(|g| g.name.clone());
        s.input_overlay_visible = self.cfg.overlay_enabled
            || self
                .active_game
                .as_ref()
                .is_some_and(|g| g.enable_input_overlay);
        s
    }

    // --- game automation --------------------------------------------------------------------

    fn handle_game(&mut self, exe: Option<&str>) {
        let next = game::match_game_profile(&self.cfg.game_profiles, exe).cloned();
        if same_game(self.active_game.as_ref(), next.as_ref()) {
            if next.is_some() {
                self.active_game = next; // pick up edited settings
            }
            return;
        }
        self.automation_error = None;
        self.apply_pending = false;
        if let Some(old) = std::mem::replace(&mut self.active_game, next) {
            self.run_hook(old.post_script.as_deref());
            if self.ws.is_some() {
                if let Err(e) = self.set_overlay_source(&old, false) {
                    self.automation_error = Some(e);
                }
            }
        }
        if let Some(new) = self.active_game.clone() {
            self.run_hook(new.pre_script.as_deref());
            self.apply_pending = true;
        }
    }

    fn run_hook(&mut self, script: Option<&str>) {
        if let Some(s) = script.filter(|s| !s.trim().is_empty()) {
            if let Err(e) = scripts::run_companion_script(s) {
                self.automation_error = Some(e);
            }
        }
    }

    fn set_overlay_source(&mut self, p: &ObsGameProfile, on: bool) -> Result<(), String> {
        let source = p.overlay_source_name.as_deref().unwrap_or_default();
        if !p.enable_input_overlay || source.is_empty() || p.obs_scene.is_empty() {
            return Ok(());
        }
        let id = self.scene_item_id(&p.obs_scene, source)?;
        self.set_item_enabled(&p.obs_scene, id, on)
    }

    /// Apply a game's collection, profile, scene, overlay source and replay buffer.
    fn apply_profile(&mut self, p: &ObsGameProfile) -> Result<(), String> {
        // Hook failures from this same transition stay visible.
        let mut errors: Vec<String> = self.automation_error.take().into_iter().collect();
        errors.extend(self.switch_setup(p).err());
        if self.ws.is_some() && !p.obs_scene.is_empty() {
            errors.extend(self.switch_scene(&p.obs_scene).err());
        }
        if self.ws.is_some() {
            errors.extend(self.set_overlay_source(p, true).err());
        }
        if self.ws.is_some() && p.auto_replay_buffer {
            errors.extend(self.start_replay().err());
        }
        join_errors(errors)
    }

    /// Switch collection/profile unless that would disturb an output the user started.
    fn switch_setup(&mut self, p: &ObsGameProfile) -> Result<(), String> {
        let collections = self.command("GetSceneCollectionList", Value::Null)?;
        let profiles = self.command("GetProfileList", Value::Null)?;
        let mut switches = Vec::new();
        for (want, current, request, field) in [
            (
                &p.obs_collection,
                &collections["currentSceneCollectionName"],
                "SetCurrentSceneCollection",
                "sceneCollectionName",
            ),
            (
                &p.obs_profile,
                &profiles["currentProfileName"],
                "SetCurrentProfile",
                "profileName",
            ),
        ] {
            if !want.is_empty() && current.as_str() != Some(want.as_str()) {
                switches.push((request, json!({ field: want })));
            }
        }
        if switches.is_empty() {
            return Ok(());
        }
        let recording = active(&self.command("GetRecordStatus", Value::Null)?);
        let streaming = active(&self.command("GetStreamStatus", Value::Null)?);
        let replay = self.replay_status()?;
        if recording || streaming || (replay && !self.replay_started_here) {
            return Err("OBS profile switch skipped: an output is active".into());
        }
        if replay {
            self.command("StopReplayBuffer", Value::Null)?;
            let deadline = Instant::now() + Duration::from_millis(1500);
            while self.replay_status()? {
                if Instant::now() >= deadline {
                    return Err("Replay buffer did not stop in time".into());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            self.replay_started_here = false;
        }
        let mut errors = Vec::new();
        for (request, data) in switches {
            errors.extend(self.command_within(request, data, SWITCH_DEADLINE).err());
            if self.ws.is_none() {
                break;
            }
        }
        join_errors(errors)
    }

    /// Replay status; a disabled replay buffer counts as inactive.
    fn replay_status(&mut self) -> Result<bool, String> {
        let result = optional(
            self.ensure_connected()?
                .request("GetReplayBufferStatus", Value::Null),
        );
        match result {
            Ok(v) => Ok(active(&v)),
            Err(e) => {
                self.note_failure(&e);
                Err(e.to_string())
            }
        }
    }

    fn start_replay(&mut self) -> Result<(), String> {
        if !self.replay_status()? {
            self.command("StartReplayBuffer", Value::Null)?;
            self.replay_started_here = true;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ws::tests::{event, mock_obs};

    const NO_EXE: &str = r"C:\x\aether-no-such-process.exe";

    fn controller(port: u16) -> ObsController {
        let mut c = ObsController::new(ObsConfig {
            auto_read_ws_config: false,
            exe_path: NO_EXE.into(),
            port,
            ..ObsConfig::default()
        });
        c.ws = Some(ObsWs::connect("127.0.0.1", port, Some("pw")).unwrap());
        c
    }

    fn reply(kind: &str, recording: bool) -> Result<Value, u64> {
        match kind {
            "GetSceneList" => Ok(json!({"currentProgramSceneName":"Game",
                "scenes":[{"sceneName":"B"},{"sceneName":"Game"}]})),
            "GetProfileList" => Ok(json!({"currentProfileName":"P","profiles":["P","Q"]})),
            "GetSceneCollectionList" => Ok(json!({"currentSceneCollectionName":"C"})),
            "GetRecordStatus" => {
                Ok(json!({"outputActive":recording,"outputTimecode":"00:00:01.000"}))
            }
            "GetStreamStatus" => Ok(json!({"outputActive":false})),
            "GetReplayBufferStatus" => Err(604),
            "GetSceneItemId" => Ok(json!({"sceneItemId":7})),
            "GetSceneItemEnabled" => Ok(json!({"sceneItemEnabled":true})),
            _ => Ok(json!({})),
        }
    }

    #[test]
    fn status_tolerates_disabled_replay_buffer() {
        let (port, _j) = mock_obs("pw", |k, _| reply(k, true));
        let mut c = controller(port);
        c.refresh_status().unwrap();
        let s = c.snapshot();
        assert!(s.ws_connected && s.recording && !s.replay_active && !s.streaming);
        assert_eq!(s.scenes, ["Game", "B"]);
        assert_eq!(s.current_scene, "Game");
        assert_eq!(s.current_profile, "P");
        assert_eq!(s.record_timecode, "00:00:01.000");
        assert_eq!(s.ws_error, None);
    }

    #[test]
    fn output_events_reach_the_controller() {
        let (port, _j) = mock_obs("pw", |k, _| match k {
            "GetRecordStatus" => Ok(json!({"outputActive": false, "__events": [
                event("RecordStateChanged", json!({"outputActive": true,
                    "outputState": "OBS_WEBSOCKET_OUTPUT_STARTED"})),
            ]})),
            "SaveReplayBuffer" => Ok(json!({"__events": [
                event("ReplayBufferSaved", json!({"savedReplayPath": "C:/v/Replay 9.mkv"})),
            ]})),
            other => reply(other, false),
        });
        let mut c = controller(port);
        c.refresh_status().unwrap();
        assert!(
            c.snapshot().recording,
            "event is newer than the polled status"
        );
        assert_eq!(c.drain_output_events(), [ObsOutputEvent::RecordingStarted]);
        c.save_replay().unwrap();
        // Captured during the command; surfaced by the next (non-blocking) collection.
        c.collect_events();
        assert_eq!(
            c.snapshot().last_replay_saved.as_deref(),
            Some("C:/v/Replay 9.mkv")
        );
        assert_eq!(
            c.drain_output_events(),
            [ObsOutputEvent::ReplaySaved {
                path: "C:/v/Replay 9.mkv".into()
            }]
        );
        assert!(c.drain_output_events().is_empty());
    }

    #[test]
    fn source_toggle_inverts_visibility() {
        let (port, j) = mock_obs("pw", |k, d| {
            if k == "SetSceneItemEnabled" {
                assert_eq!(d["sceneItemEnabled"], false);
                assert_eq!(d["sceneItemId"], 7);
            }
            reply(k, false)
        });
        let mut c = controller(port);
        assert_eq!(c.toggle_source_visibility("Game", "Overlay"), Ok(false));
        drop(c);
        assert_eq!(
            j.join().unwrap(),
            [
                "GetSceneItemId",
                "GetSceneItemEnabled",
                "SetSceneItemEnabled"
            ]
        );
    }

    #[test]
    fn apply_switches_everything_when_idle() {
        let (port, j) = mock_obs("pw", |k, _| reply(k, false));
        let mut c = controller(port);
        let p = ObsConfig::default().game_profiles.remove(0);
        c.apply_profile(&p).unwrap();
        assert!(c.replay_started_here);
        drop(c);
        let seen = j.join().unwrap();
        let sets: Vec<_> = seen.iter().filter(|s| !s.starts_with("Get")).collect();
        assert_eq!(
            sets,
            [
                "SetCurrentSceneCollection",
                "SetCurrentProfile",
                "SetCurrentProgramScene",
                "StartReplayBuffer"
            ]
        );
    }

    #[test]
    fn apply_never_switches_profile_while_recording() {
        let (port, j) = mock_obs("pw", |k, _| reply(k, true));
        let mut c = controller(port);
        let p = ObsConfig::default().game_profiles.remove(0);
        assert!(c.apply_profile(&p).unwrap_err().contains("skipped"));
        drop(c);
        let seen = j.join().unwrap();
        assert!(!seen.iter().any(|s| s == "SetCurrentProfile"));
        assert!(!seen.iter().any(|s| s == "SetCurrentSceneCollection"));
    }

    #[test]
    fn game_transitions_fire_once() {
        let mut c = ObsController::new(ObsConfig {
            exe_path: NO_EXE.into(),
            game_profiles: crate::game::test_profiles(),
            ..ObsConfig::default()
        });
        let s = c.poll(Some(r"C:\g\genshinimpact.exe"));
        assert_eq!(
            s.active_game_profile.as_deref(),
            Some("Genshin Impact Replay")
        );
        assert!(!s.running && !s.ws_connected && s.ws_error.is_none());
        assert!(c.apply_pending);
        c.apply_pending = false;
        c.poll(Some("GenshinImpact.exe"));
        assert!(!c.apply_pending, "no re-entry while the game stays active");
        assert_eq!(c.poll(None).active_game_profile, None);
    }

    #[test]
    fn hooks_run_once_per_transition() {
        let dir = std::env::temp_dir().join(format!("aether-obs-hooks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = |name: &str| {
            let path = dir.join(format!("{name}.cmd"));
            std::fs::write(&path, format!("@echo x>>{name}.out\r\n")).unwrap();
            Some(path.to_string_lossy().into_owned())
        };
        let mut cfg = ObsConfig {
            exe_path: NO_EXE.into(),
            game_profiles: crate::game::test_profiles(),
            ..ObsConfig::default()
        };
        cfg.game_profiles[0].pre_script = script("pre");
        cfg.game_profiles[0].post_script = script("post");
        let mut c = ObsController::new(cfg);
        for exe in [
            Some("GenshinImpact.exe"),
            Some("GenshinImpact.exe"),
            None,
            None,
        ] {
            c.poll(exe);
        }
        let lines = |name: &str| {
            std::fs::read_to_string(dir.join(format!("{name}.out")))
                .map_or(0, |t| t.lines().count())
        };
        let end = Instant::now() + Duration::from_secs(15);
        while (lines("pre"), lines("post")) != (1, 1) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(50));
        }
        std::thread::sleep(Duration::from_millis(500));
        let counts = (lines("pre"), lines("post"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(counts, (1, 1));
    }

    #[test]
    fn census_running_skips_process_sweep_and_status_cadence() {
        let mut c = ObsController::new(ObsConfig {
            exe_path: NO_EXE.into(),
            ..ObsConfig::default()
        });
        assert!(c.poll_with_running(Some(true), None).running, "census value is used verbatim");
        assert!(c.last_process.is_none(), "no process sweep when the census answers");
        assert!(!c.poll_with_running(Some(false), None).running);
        assert_eq!(c.status_interval(), STATUS_INTERVAL_IDLE);
        c.snap.recording = true;
        assert_eq!(c.status_interval(), STATUS_INTERVAL_ACTIVE);
        assert_eq!(c.process_name(), "aether-no-such-process.exe");
    }

    #[test]
    fn loopback_detection() {
        assert!(is_loopback("LOCALHOST") && is_loopback("127.0.0.1") && is_loopback("::1"));
        assert!(!is_loopback("192.168.1.2") && !is_loopback("obs.example"));
    }
}
