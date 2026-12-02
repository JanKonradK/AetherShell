//! Global media transport keys.

use windows::Win32::UI::Input::KeyboardAndMouse::{
    SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_MEDIA_NEXT_TRACK, VK_MEDIA_PLAY_PAUSE,
    VK_MEDIA_PREV_TRACK,
};

fn key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT { wVk: vk, dwFlags: KEYEVENTF_EXTENDEDKEY | flags, ..Default::default() },
        },
    }
}

fn tap(vk: VIRTUAL_KEY) {
    let inputs = [key_input(vk, KEYBD_EVENT_FLAGS(0)), key_input(vk, KEYEVENTF_KEYUP)];
    // SAFETY: fully initialised INPUT array with the matching element size.
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) };
}

pub fn media_play_pause() {
    tap(VK_MEDIA_PLAY_PAUSE);
}

pub fn media_next() {
    tap(VK_MEDIA_NEXT_TRACK);
}

pub fn media_prev() {
    tap(VK_MEDIA_PREV_TRACK);
}
