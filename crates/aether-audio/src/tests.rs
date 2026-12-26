use super::*;
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};

#[test]
fn summary_uses_default_device() {
    assert_eq!(default_summary(&[]).device_name, NO_DEVICE);
    let devs = [
        AudioDeviceItem { name: "A".into(), volume_pct: 10, ..Default::default() },
        AudioDeviceItem {
            name: "B".into(),
            volume_pct: 40,
            muted: true,
            is_default: true,
            ..Default::default()
        },
    ];
    let s = default_summary(&devs);
    assert_eq!((s.device_name.as_str(), s.volume_pct, s.muted), ("B", 40, true));
}

fn check_snapshot() {
    let snap = AudioMixer::new().snapshot();
    for d in snap.outputs.iter().chain(&snap.inputs) {
        assert!(!d.id.is_empty() && !d.name.is_empty());
        assert!(d.volume_pct <= 100 && (0.0..=1.0).contains(&d.peak));
    }
    assert!(snap.outputs.iter().filter(|d| d.is_default).count() <= 1);
    for s in &snap.sessions {
        assert!(!s.id.is_empty() && !s.process_name.is_empty() && !s.display_name.is_empty());
        assert!(s.volume_pct <= 100 && (0.0..=1.0).contains(&s.peak));
    }
}

#[test]
fn com_smoke_on_fresh_sta_and_mta_threads() {
    for mode in [None, Some(COINIT_APARTMENTTHREADED), Some(COINIT_MULTITHREADED)] {
        // SAFETY: dedicated test thread initializes and balances COM apartment cleanup.
        std::thread::spawn(move || unsafe {
            if let Some(mode) = mode {
                CoInitializeEx(None, mode).unwrap();
            }
            check_snapshot();
            check_snapshot();
            if mode.is_some() {
                CoUninitialize();
            }
        })
        .join()
        .unwrap();
    }
}

#[test]
fn unknown_ids_are_clean_errors() {
    let m = AudioMixer::new();
    assert!(m.set_device_volume("bogus", AudioFlow::Render, 50).is_err());
    assert!(m.toggle_device_mute("bogus", AudioFlow::Capture).is_err());
    assert!(m.set_default_device("bogus").is_err());
    assert!(m.set_default_device("").is_err());
    assert!(m.set_default_device_for("", AudioFlow::Capture).is_err());
    assert!(m.set_default_input("bogus").is_err());
    assert!(m.set_device_volume("bogus", AudioFlow::Capture, 10).is_err());
    // Flow mismatch is refused before anything is written.
    let snap = m.snapshot();
    if let Some(out) = snap.outputs.first() {
        assert!(m.set_default_input(&out.id).unwrap_err().contains("Capture"));
    }
    if let Some(inp) = snap.inputs.first() {
        assert!(m.set_default_device_for(&inp.id, AudioFlow::Render).is_err());
    }
    assert!(m.set_session_volume("bogus", 50).is_err());
    assert!(m.toggle_session_mute("").is_err());
}

#[test]
fn flow_mismatch_is_rejected() {
    let m = AudioMixer::new();
    if let Some(d) = m.snapshot().outputs.first() {
        assert!(m.toggle_device_mute(&d.id, AudioFlow::Capture).is_err());
    }
}

/// Re-applies each role's current default, so system state is unchanged.
#[test]
#[ignore = "writes (unchanged) default endpoint roles on the live system"]
fn live_policy_reapply() {
    win::with_enumerator(|en| {
        for flow in [eRender, eCapture] {
            for role in policy::ROLES {
                // SAFETY: COM enumerator is live on this thread.
                if let Ok(dev) = unsafe { en.GetDefaultAudioEndpoint(flow, role) } {
                    let id = device_id(&dev).unwrap();
                    policy::set_default_roles(&id, &[role])?;
                    // SAFETY: COM enumerator is live on this thread.
                    let after = unsafe { en.GetDefaultAudioEndpoint(flow, role) }.unwrap();
                    assert_eq!(device_id(&after).unwrap(), id);
                }
            }
        }
        Ok(())
    })
    .unwrap();
}

#[test]
#[ignore = "prints the live mixer state"]
fn live_dump() {
    println!("{:#?}", AudioMixer::new().snapshot());
}
