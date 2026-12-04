//! System ▸ Sound: default output and input, master and microphone volume, and the per-app mixer
//! (`aether_audio::AudioMixer`; every write carries AetherShell's event context).

use aether_types::{AudioDeviceItem, AudioFlow};

use super::jobs::Job;
use super::{card, note, MenuItem, MenuKind, Pick, Row, SysSlider, SysState, Trail};
use crate::settings_ui::Ui;

fn devices(sys: &SysState, flow: AudioFlow) -> &[AudioDeviceItem] {
    match (sys.sound.as_ref(), flow) {
        (Some(s), AudioFlow::Render) => &s.outputs,
        (Some(s), AudioFlow::Capture) => &s.inputs,
        (None, _) => &[],
    }
}

pub(super) fn default_job(sys: &SysState, flow: AudioFlow, i: usize) -> Option<Job> {
    let d = devices(sys, flow).get(i)?;
    (!d.is_default).then(|| Job::DefaultAudio(d.id.clone(), flow))
}

pub(super) fn menu(sys: &SysState, kind: MenuKind) -> Vec<MenuItem> {
    let (flow, pick): (AudioFlow, fn(u16) -> Pick) = match kind {
        MenuKind::Output => (AudioFlow::Render, Pick::Output),
        _ => (AudioFlow::Capture, Pick::Input),
    };
    devices(sys, flow)
        .iter()
        .enumerate()
        .map(|(i, d)| MenuItem::choice(d.name.clone(), pick(i as u16), d.is_default))
        .collect()
}

fn default_name(list: &[AudioDeviceItem]) -> String {
    list.iter().find(|d| d.is_default).map_or_else(|| "None".to_string(), |d| d.name.clone())
}

pub(super) fn draw(ui: &mut Ui<'_>) {
    let st = ui.st;
    let Some(s) = st.sys.sound.as_deref() else {
        note(ui, "Reading your audio devices\u{2026}");
        return;
    };
    let mut rows = vec![Row::new("Output device", Trail::Picker(default_name(&s.outputs), MenuKind::Output))
        .spec("system.sound.output")];
    if !s.outputs.is_empty() {
        rows.push(Row::new("Volume", Trail::Slider(SysSlider::Master)));
    }
    card(ui, "Output", &rows);

    let mut rows = vec![Row::new("Input device", Trail::Picker(default_name(&s.inputs), MenuKind::Input))
        .spec("system.sound.input")];
    if !s.inputs.is_empty() {
        rows.push(Row::new("Microphone volume", Trail::Slider(SysSlider::Mic)));
    }
    card(ui, "Input", &rows);

    let rows: Vec<Row<'_>> = s
        .sessions
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let name = if x.display_name.trim().is_empty() { x.process_name.trim_end_matches(".exe") } else { &x.display_name };
            let row = Row::new(name.to_string(), Trail::Slider(SysSlider::Session(i as u16)));
            if i == 0 { row.spec("system.sound.mixer") } else { row }
        })
        .collect();
    if rows.is_empty() {
        card(ui, "Volume mixer", &[Row::new("No apps are playing sound", Trail::None).spec("system.sound.mixer")]);
    } else {
        card(ui, "Volume mixer", &rows);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings_ui::system::tests::sample;

    #[test]
    fn pickers_check_the_default_and_skip_it() {
        let sys = sample();
        let m = menu(&sys, MenuKind::Output);
        assert_eq!(m.iter().filter(|x| x.checked).count(), 1);
        assert!(default_job(&sys, AudioFlow::Render, 0).is_none(), "already default");
        assert!(matches!(default_job(&sys, AudioFlow::Render, 1), Some(Job::DefaultAudio(id, AudioFlow::Render)) if id == "hp"));
        assert!(default_job(&sys, AudioFlow::Capture, 5).is_none());
        assert_eq!(menu(&sys, MenuKind::Input).len(), 1);
    }
}
