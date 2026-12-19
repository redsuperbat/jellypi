//! TV remote over HDMI-CEC.
//!
//! Jellyview registers itself with the TV as a CEC playback device and reads the
//! remote's button presses ("User Control Pressed") straight from the kernel's CEC
//! adapter, `/dev/cec0` on a Raspberry Pi. The TV only forwards navigation and
//! playback buttons to a playback device; volume, power and input stay with the TV.
//!
//! The kernel can also turn CEC buttons into keyboard events. Jellyview switches
//! that off when it registers, so every button arrives once, here, and also reaches
//! Jellyview while mpv has the keyboard focus.
//!
//! `JELLYVIEW_CEC_DEVICE` picks another adapter; `off` disables CEC.

use futures::channel::mpsc::UnboundedReceiver;

/// A remote control button Jellyview acts on.
// Only the CEC listener (Linux) produces all of them.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteKey {
    Up,
    Down,
    Left,
    Right,
    Select,
    Back,
    Home,
    Play,
    Pause,
    PlayPause,
    Stop,
    Rewind,
    FastForward,
    /// A number button, 0 to 9.
    Digit(u8),
}

impl RemoteKey {
    /// Maps a CEC "UI command" code (CEC 1.4 table 30) to a button.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub fn from_cec(code: u8) -> Option<Self> {
        Some(match code {
            0x00 => Self::Select,
            0x01 => Self::Up,
            0x02 => Self::Down,
            0x03 => Self::Left,
            0x04 => Self::Right,
            0x09 => Self::Home, // Device Root Menu
            0x0d => Self::Back, // Exit; most remotes send it for Back/Return
            0x20..=0x29 => Self::Digit(code - 0x20),
            0x44 | 0x60 => Self::Play,
            0x45 | 0x64 => Self::Stop,
            0x46 => Self::Pause,
            0x48 => Self::Rewind,
            0x49 => Self::FastForward,
            0x61 => Self::PlayPause,
            _ => return None,
        })
    }
}

/// Starts listening to the TV remote. Returns None when there is no CEC adapter.
pub fn spawn() -> Option<UnboundedReceiver<RemoteKey>> {
    let device = std::env::var("JELLYVIEW_CEC_DEVICE").unwrap_or_else(|_| "/dev/cec0".into());
    if device == "off" {
        return None;
    }
    imp::spawn(device)
}

#[cfg(not(target_os = "linux"))]
mod imp {
    use super::*;

    pub fn spawn(_device: String) -> Option<UnboundedReceiver<RemoteKey>> {
        None
    }
}

#[cfg(target_os = "linux")]
mod imp {
    //! The kernel's CEC API (`linux/cec.h`), used through ioctls.

    use std::fs::{File, OpenOptions};
    use std::io;
    use std::os::fd::AsRawFd;
    use std::time::Duration;

    use futures::channel::mpsc::{UnboundedSender, unbounded};

    use super::*;

    const MAX_MSG_SIZE: usize = 16;
    const MAX_LOG_ADDRS: usize = 4;

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct CecMsg {
        tx_ts: u64,
        rx_ts: u64,
        len: u32,
        timeout: u32,
        sequence: u32,
        flags: u32,
        msg: [u8; MAX_MSG_SIZE],
        reply: u8,
        rx_status: u8,
        tx_status: u8,
        tx_arb_lost_cnt: u8,
        tx_nack_cnt: u8,
        tx_low_drive_cnt: u8,
        tx_error_cnt: u8,
    }

    impl CecMsg {
        fn new(bytes: &[u8]) -> Self {
            // SAFETY: plain integers and byte arrays; all-zero is valid.
            let mut msg: Self = unsafe { std::mem::zeroed() };
            msg.len = bytes.len() as u32;
            msg.msg[..bytes.len()].copy_from_slice(bytes);
            msg
        }

        fn bytes(&self) -> &[u8] {
            &self.msg[..(self.len as usize).min(MAX_MSG_SIZE)]
        }
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct CecLogAddrs {
        log_addr: [u8; MAX_LOG_ADDRS],
        log_addr_mask: u16,
        cec_version: u8,
        num_log_addrs: u8,
        vendor_id: u32,
        flags: u32,
        osd_name: [u8; 15],
        primary_device_type: [u8; MAX_LOG_ADDRS],
        log_addr_type: [u8; MAX_LOG_ADDRS],
        all_device_types: [u8; MAX_LOG_ADDRS],
        features: [[u8; 12]; MAX_LOG_ADDRS],
    }

    impl CecLogAddrs {
        fn zeroed() -> Self {
            // SAFETY: plain integers and byte arrays; all-zero is valid.
            unsafe { std::mem::zeroed() }
        }
    }

    const fn ioc(dir: u32, nr: u32, size: usize) -> u32 {
        (dir << 30) | ((size as u32) << 16) | ((b'a' as u32) << 8) | nr
    }
    const IOC_WRITE: u32 = 1;
    const IOC_READ: u32 = 2;
    const ADAP_G_PHYS_ADDR: u32 = ioc(IOC_READ, 1, size_of::<u16>());
    const ADAP_G_LOG_ADDRS: u32 = ioc(IOC_READ, 3, size_of::<CecLogAddrs>());
    const ADAP_S_LOG_ADDRS: u32 = ioc(IOC_READ | IOC_WRITE, 4, size_of::<CecLogAddrs>());
    const TRANSMIT: u32 = ioc(IOC_READ | IOC_WRITE, 5, size_of::<CecMsg>());
    const RECEIVE: u32 = ioc(IOC_READ | IOC_WRITE, 6, size_of::<CecMsg>());
    const S_MODE: u32 = ioc(IOC_WRITE, 9, size_of::<u32>());

    const MODE_INITIATOR: u32 = 0x01;
    const MODE_FOLLOWER: u32 = 0x10;
    const CEC_VERSION_2_0: u8 = 6;
    const VENDOR_ID_NONE: u32 = 0xffff_ffff;
    const PRIM_DEVTYPE_PLAYBACK: u8 = 4;
    const LOG_ADDR_TYPE_PLAYBACK: u8 = 3;
    const ALL_DEVTYPE_PLAYBACK: u8 = 0x10;
    const LOG_ADDR_INVALID: u8 = 0xff;
    const BROADCAST: u8 = 0x0f;

    const MSG_ACTIVE_SOURCE: u8 = 0x82;
    const MSG_REQUEST_ACTIVE_SOURCE: u8 = 0x85;
    const MSG_SET_STREAM_PATH: u8 = 0x86;
    const MSG_ROUTING_CHANGE: u8 = 0x80;
    const MSG_MENU_REQUEST: u8 = 0x8d;
    const MSG_MENU_STATUS: u8 = 0x8e;
    const MSG_USER_CONTROL_PRESSED: u8 = 0x44;
    const MSG_USER_CONTROL_RELEASED: u8 = 0x45;
    const MSG_FEATURE_ABORT: u8 = 0x00;
    const MSG_GIVE_DEVICE_POWER_STATUS: u8 = 0x8f;
    const MSG_REPORT_POWER_STATUS: u8 = 0x90;
    const POWER_STATUS_ON: u8 = 0x00;
    const MENU_ACTIVATED: u8 = 0x00;
    const ABORT_UNRECOGNIZED: u8 = 0x00;

    /// Name the TV shows for this device (at most 14 bytes).
    const OSD_NAME: &[u8] = b"Jellyview";

    fn ioctl<T>(file: &File, request: u32, arg: &mut T) -> io::Result<()> {
        // SAFETY: `arg` is the #[repr(C)] struct the request is defined for.
        let ret = unsafe { libc::ioctl(file.as_raw_fd(), request as _, arg as *mut T) };
        if ret < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn spawn(device: String) -> Option<UnboundedReceiver<RemoteKey>> {
        let file = match OpenOptions::new().read(true).write(true).open(&device) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                log::debug!("no CEC adapter at {device}");
                return None;
            }
            Err(err) => {
                log::warn!("cannot open {device}, the TV remote won't work: {err}");
                return None;
            }
        };
        if let Err(err) = configure(&file) {
            log::warn!("cannot register with the TV over {device}: {err}");
            return None;
        }
        log::info!("listening to the TV remote on {device}");

        let (tx, rx) = unbounded();
        std::thread::Builder::new()
            .name("jellyview-cec".into())
            .spawn(move || listen(file, tx))
            .ok()?;
        Some(rx)
    }

    /// Registers as a playback device, without the kernel's remote-to-keyboard passthrough.
    fn configure(file: &File) -> io::Result<()> {
        // Logical addresses can only be set while none are: something else (e.g. a
        // `cec-ctl --playback` run by hand) may have set them before.
        let mut current = CecLogAddrs::zeroed();
        ioctl(file, ADAP_G_LOG_ADDRS, &mut current)?;
        if current.num_log_addrs > 0 {
            ioctl(file, ADAP_S_LOG_ADDRS, &mut CecLogAddrs::zeroed())?;
        }

        let mut addrs = CecLogAddrs::zeroed();
        addrs.cec_version = CEC_VERSION_2_0;
        addrs.vendor_id = VENDOR_ID_NONE;
        addrs.num_log_addrs = 1;
        addrs.osd_name[..OSD_NAME.len()].copy_from_slice(OSD_NAME);
        addrs.primary_device_type[0] = PRIM_DEVTYPE_PLAYBACK;
        addrs.log_addr_type[0] = LOG_ADDR_TYPE_PLAYBACK;
        addrs.all_device_types[0] = ALL_DEVTYPE_PLAYBACK;
        // The kernel claims the address now, or once the TV is connected, and claims
        // it again after the TV is unplugged or switched off.
        ioctl(file, ADAP_S_LOG_ADDRS, &mut addrs)?;

        let mut mode = MODE_INITIATOR | MODE_FOLLOWER;
        ioctl(file, S_MODE, &mut mode)
    }

    fn listen(file: File, tx: UnboundedSender<RemoteKey>) {
        let mut active_source = false;
        let mut errors = 0;
        loop {
            // timeout 0: block until a message arrives.
            let mut msg = CecMsg::new(&[]);
            if let Err(err) = ioctl(&file, RECEIVE, &mut msg) {
                errors += 1;
                if errors >= 10 {
                    log::warn!("CEC stopped, the TV remote won't work: {err}");
                    return;
                }
                log::debug!("CEC receive failed: {err}");
                std::thread::sleep(Duration::from_secs(1));
                continue;
            }
            errors = 0;

            let bytes = msg.bytes();
            log::debug!("CEC <- {bytes:02x?}");
            let (Some(&header), Some(&opcode)) = (bytes.first(), bytes.get(1)) else {
                continue; // poll
            };
            let (from, to) = (header >> 4, header & 0x0f);
            match opcode {
                MSG_USER_CONTROL_PRESSED => {
                    let Some(&code) = bytes.get(2) else { continue };
                    match RemoteKey::from_cec(code) {
                        Some(key) => {
                            if tx.unbounded_send(key).is_err() {
                                return; // the UI is gone
                            }
                        }
                        None => log::info!("TV remote button {code:#04x} has no action"),
                    }
                }
                // The kernel leaves this to the follower. TVs ask before they let
                // the remote control a device (a TCL's T-Link "Guide Menu" keeps
                // sending "power on" until the answer is "on"), so we're always on.
                MSG_GIVE_DEVICE_POWER_STATUS if to != BROADCAST => {
                    transmit(
                        &file,
                        &[(to << 4) | from, MSG_REPORT_POWER_STATUS, POWER_STATUS_ON],
                    );
                }
                // Some TVs only send buttons once the device says its menu is open.
                MSG_MENU_REQUEST if to != BROADCAST => {
                    transmit(&file, &[(to << 4) | from, MSG_MENU_STATUS, MENU_ACTIVATED]);
                }
                // The TV switched to an input: claim it if it is ours.
                MSG_SET_STREAM_PATH | MSG_ROUTING_CHANGE => {
                    let target = match opcode {
                        MSG_SET_STREAM_PATH => bytes.get(2..4),
                        _ => bytes.get(4..6),
                    };
                    let ours = phys_addr(&file);
                    active_source = target == Some(&ours[..]);
                    if active_source {
                        announce_active_source(&file, ours);
                    }
                }
                MSG_ACTIVE_SOURCE => active_source = false,
                MSG_REQUEST_ACTIVE_SOURCE if active_source => {
                    announce_active_source(&file, phys_addr(&file));
                }
                // As a follower we must refuse what we don't support, or the TV waits
                // for an answer. (The kernel answers the basics itself: name,
                // version, physical address, vendor ID.)
                MSG_FEATURE_ABORT | MSG_USER_CONTROL_RELEASED => {}
                _ if to != BROADCAST => {
                    transmit(
                        &file,
                        &[
                            (to << 4) | from,
                            MSG_FEATURE_ABORT,
                            opcode,
                            ABORT_UNRECOGNIZED,
                        ],
                    );
                }
                _ => {}
            }
        }
    }

    fn phys_addr(file: &File) -> [u8; 2] {
        let mut addr: u16 = 0xffff;
        let _ = ioctl(file, ADAP_G_PHYS_ADDR, &mut addr);
        addr.to_be_bytes()
    }

    fn announce_active_source(file: &File, phys_addr: [u8; 2]) {
        let mut addrs = CecLogAddrs::zeroed();
        if ioctl(file, ADAP_G_LOG_ADDRS, &mut addrs).is_err()
            || addrs.num_log_addrs == 0
            || addrs.log_addr[0] == LOG_ADDR_INVALID
        {
            return;
        }
        let header = (addrs.log_addr[0] << 4) | BROADCAST;
        transmit(
            file,
            &[header, MSG_ACTIVE_SOURCE, phys_addr[0], phys_addr[1]],
        );
    }

    fn transmit(file: &File, bytes: &[u8]) {
        log::debug!("CEC -> {bytes:02x?}");
        let mut msg = CecMsg::new(bytes);
        if let Err(err) = ioctl(file, TRANSMIT, &mut msg) {
            log::debug!("CEC transmit failed: {err}");
        }
    }

    // The structs and ioctl numbers must match `linux/cec.h` (as compiled on
    // aarch64 and x86_64); checked at compile time.
    const _: () = {
        assert!(size_of::<CecMsg>() == 56);
        assert!(size_of::<CecLogAddrs>() == 92);
        assert!(RECEIVE == 0xc038_6106);
        assert!(ADAP_S_LOG_ADDRS == 0xc05c_6104);
    };
}

#[cfg(test)]
mod tests {
    use super::RemoteKey;

    #[test]
    fn maps_navigation_buttons() {
        assert_eq!(RemoteKey::from_cec(0x00), Some(RemoteKey::Select));
        assert_eq!(RemoteKey::from_cec(0x01), Some(RemoteKey::Up));
        assert_eq!(RemoteKey::from_cec(0x0d), Some(RemoteKey::Back));
        assert_eq!(RemoteKey::from_cec(0x20), Some(RemoteKey::Digit(0)));
        assert_eq!(RemoteKey::from_cec(0x29), Some(RemoteKey::Digit(9)));
        // Volume stays with the TV.
        assert_eq!(RemoteKey::from_cec(0x41), None);
    }
}
