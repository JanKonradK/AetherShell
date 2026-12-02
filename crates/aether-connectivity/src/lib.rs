//! VPN, Bluetooth/USB device telemetry, and LocalSend peer discovery for AetherShell.

mod devices;
mod localsend;
pub mod radios;
mod vpn;
pub mod wifi;
mod win;

pub use devices::{open_bluetooth_settings, scan_devices};
pub use localsend::{
    launch_localsend, open_receive_dir, send_file_with_localsend, send_files_with_localsend,
    LocalSendListener,
};
pub use radios::set_radio;
pub use vpn::{scan_vpns, toggle_vpn};
pub use wifi::{ethernet_connected, wifi_tile};
