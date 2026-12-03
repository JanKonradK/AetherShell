//! VPN, Wi-Fi, Ethernet, Bluetooth/USB device telemetry, and LocalSend peer discovery for AetherShell.

pub mod bluetooth;
mod devices;
pub mod ethernet;
mod localsend;
pub mod net_watch;
pub mod radios;
mod vpn;
pub mod wifi;
mod win;

pub use devices::{open_bluetooth_settings, scan_devices};
pub use ethernet::EthernetInfo;
pub use localsend::{
    launch_localsend, open_receive_dir, send_file_with_localsend, send_files_with_localsend,
    LocalSendListener,
};
pub use net_watch::IpChangeWatcher;
pub use radios::set_radio;
pub use vpn::{scan_vpns, scan_vpns_with, toggle_vpn};
pub use wifi::{ethernet_connected, wifi_tile};
