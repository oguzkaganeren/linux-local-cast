use crate::protocol::{
    GamepadStatePacket, GP_BTN_A, GP_BTN_B, GP_BTN_BACK, GP_BTN_GUIDE, GP_BTN_LB, GP_BTN_LS,
    GP_BTN_RB, GP_BTN_RS, GP_BTN_START, GP_BTN_X, GP_BTN_Y, GP_DPAD_DOWN, GP_DPAD_LEFT,
    GP_DPAD_RIGHT, GP_DPAD_UP,
};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0x00;

const BUS_USB: u16 = 0x03;

// Standard Linux evdev Xbox 360 gamepad button & axis codes
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

const UI_DEV_CREATE: libc::c_ulong = 0x5501;
const UI_DEV_DESTROY: libc::c_ulong = 0x5502;
const UI_DEV_SETUP: libc::c_ulong = 0x405c5503;
const UI_ABS_SETUP: libc::c_ulong = 0x401c5504;
const UI_SET_EVBIT: libc::c_ulong = 0x40045564;
const UI_SET_KEYBIT: libc::c_ulong = 0x40045565;
const UI_SET_ABSBIT: libc::c_ulong = 0x40045567;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    absinfo: InputAbsInfo,
}

#[repr(C)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

/// Virtual Linux `/dev/uinput` Xbox 360 gamepad driven by Android TV Bluetooth controller events.
/// Recognized natively by Steam, Proton, SDL2/SDL3, and Linux games.
pub struct VirtualGamepad {
    file: File,
    prev: GamepadStatePacket,
}

impl VirtualGamepad {
    pub fn create() -> io::Result<Self> {
        #[cfg(not(target_os = "linux"))]
        {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "uinput virtual gamepad is only supported on Linux",
            ));
        }

        #[cfg(target_os = "linux")]
        {
            let file = OpenOptions::new().write(true).open("/dev/uinput")?;
            let fd = file.as_raw_fd();

            let ioctl_int = |req: libc::c_ulong, val: u16| -> io::Result<()> {
                let rc = unsafe { libc::ioctl(fd, req, val as libc::c_int) };
                if rc < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            };

            ioctl_int(UI_SET_EVBIT, EV_KEY)?;
            ioctl_int(UI_SET_EVBIT, EV_ABS)?;

            for btn in [
                BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START,
                BTN_MODE, BTN_THUMBL, BTN_THUMBR,
            ] {
                ioctl_int(UI_SET_KEYBIT, btn)?;
            }

            let axes: [(u16, i32, i32, i32, i32); 8] = [
                (ABS_X, -32768, 32767, 16, 128),
                (ABS_Y, -32768, 32767, 16, 128),
                (ABS_RX, -32768, 32767, 16, 128),
                (ABS_RY, -32768, 32767, 16, 128),
                (ABS_Z, 0, 255, 0, 0),
                (ABS_RZ, 0, 255, 0, 0),
                (ABS_HAT0X, -1, 1, 0, 0),
                (ABS_HAT0Y, -1, 1, 0, 0),
            ];

            for (code, min, max, fuzz, flat) in axes {
                ioctl_int(UI_SET_ABSBIT, code)?;
                let abs_setup = UinputAbsSetup {
                    code,
                    absinfo: InputAbsInfo {
                        value: 0,
                        minimum: min,
                        maximum: max,
                        fuzz,
                        flat,
                        resolution: 0,
                    },
                };
                let rc = unsafe { libc::ioctl(fd, UI_ABS_SETUP, &abs_setup) };
                if rc < 0 {
                    return Err(io::Error::last_os_error());
                }
            }

            let mut name = [0u8; 80];
            let label = b"LocalCast Virtual Xbox 360 Pad";
            name[..label.len()].copy_from_slice(label);
            let setup = UinputSetup {
                id: InputId {
                    bustype: BUS_USB,
                    vendor: 0x045e,  // Microsoft
                    product: 0x028e, // Xbox 360 Controller
                    version: 0x0110,
                },
                name,
                ff_effects_max: 0,
            };

            let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP, &setup) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }

            log::info!("Created Linux /dev/uinput virtual Xbox 360 gamepad");
            Ok(Self {
                file,
                prev: GamepadStatePacket::default(),
            })
        }
    }

    pub fn apply_state(&mut self, state: GamepadStatePacket) -> io::Result<()> {
        let mut events: Vec<InputEvent> = Vec::with_capacity(24);
        let push_ev = |list: &mut Vec<InputEvent>, type_: u16, code: u16, value: i32| {
            list.push(InputEvent {
                time: libc::timeval {
                    tv_sec: 0,
                    tv_usec: 0,
                },
                type_,
                code,
                value,
            });
        };

        let btn_diff = self.prev.buttons ^ state.buttons;
        if btn_diff != 0 {
            let mappings: [(u16, u16); 11] = [
                (GP_BTN_A, BTN_SOUTH),
                (GP_BTN_B, BTN_EAST),
                (GP_BTN_X, BTN_WEST),
                (GP_BTN_Y, BTN_NORTH),
                (GP_BTN_LB, BTN_TL),
                (GP_BTN_RB, BTN_TR),
                (GP_BTN_BACK, BTN_SELECT),
                (GP_BTN_START, BTN_START),
                (GP_BTN_GUIDE, BTN_MODE),
                (GP_BTN_LS, BTN_THUMBL),
                (GP_BTN_RS, BTN_THUMBR),
            ];
            for (mask, code) in mappings {
                if (btn_diff & mask) != 0 {
                    let pressed = if (state.buttons & mask) != 0 { 1 } else { 0 };
                    push_ev(&mut events, EV_KEY, code, pressed);
                }
            }

            let prev_hat_x = dpad_hat(self.prev.buttons, GP_DPAD_LEFT, GP_DPAD_RIGHT);
            let cur_hat_x = dpad_hat(state.buttons, GP_DPAD_LEFT, GP_DPAD_RIGHT);
            if prev_hat_x != cur_hat_x {
                push_ev(&mut events, EV_ABS, ABS_HAT0X, cur_hat_x);
            }
            let prev_hat_y = dpad_hat(self.prev.buttons, GP_DPAD_UP, GP_DPAD_DOWN);
            let cur_hat_y = dpad_hat(state.buttons, GP_DPAD_UP, GP_DPAD_DOWN);
            if prev_hat_y != cur_hat_y {
                push_ev(&mut events, EV_ABS, ABS_HAT0Y, cur_hat_y);
            }
        }

        if self.prev.lx != state.lx {
            push_ev(&mut events, EV_ABS, ABS_X, state.lx as i32);
        }
        if self.prev.ly != state.ly {
            push_ev(&mut events, EV_ABS, ABS_Y, state.ly as i32);
        }
        if self.prev.rx != state.rx {
            push_ev(&mut events, EV_ABS, ABS_RX, state.rx as i32);
        }
        if self.prev.ry != state.ry {
            push_ev(&mut events, EV_ABS, ABS_RY, state.ry as i32);
        }
        if self.prev.lt != state.lt {
            push_ev(&mut events, EV_ABS, ABS_Z, state.lt as i32);
        }
        if self.prev.rt != state.rt {
            push_ev(&mut events, EV_ABS, ABS_RZ, state.rt as i32);
        }

        if !events.is_empty() {
            push_ev(&mut events, EV_SYN, SYN_REPORT, 0);
            let bytes = unsafe {
                std::slice::from_raw_parts(
                    events.as_ptr() as *const u8,
                    events.len() * std::mem::size_of::<InputEvent>(),
                )
            };
            self.file.write_all(bytes)?;
        }

        self.prev = state;
        Ok(())
    }
}

impl Drop for VirtualGamepad {
    fn drop(&mut self) {
        let _ = self.apply_state(GamepadStatePacket::default());
        #[cfg(target_os = "linux")]
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
        log::info!("Destroyed virtual Xbox 360 gamepad");
    }
}

fn dpad_hat(buttons: u16, neg_mask: u16, pos_mask: u16) -> i32 {
    let neg = (buttons & neg_mask) != 0;
    let pos = (buttons & pos_mask) != 0;
    match (neg, pos) {
        (true, false) => -1,
        (false, true) => 1,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uinput_struct_sizes_match_linux_abi() {
        assert_eq!(std::mem::size_of::<UinputSetup>(), 92);
        assert_eq!(std::mem::size_of::<UinputAbsSetup>(), 28);
    }

    #[test]
    fn gamepad_packet_roundtrips_and_dpad_hat_computes_correctly() {
        let pkt = GamepadStatePacket {
            buttons: GP_BTN_A | GP_BTN_RB | GP_DPAD_LEFT | GP_DPAD_DOWN,
            lx: -16384,
            ly: 32767,
            rx: 1234,
            ry: -4321,
            lt: 200,
            rt: 255,
            pad_id: 0,
        };
        let encoded = pkt.encode();
        let decoded = GamepadStatePacket::decode(&encoded).unwrap();
        assert_eq!(decoded, pkt);
        assert_eq!(dpad_hat(decoded.buttons, GP_DPAD_LEFT, GP_DPAD_RIGHT), -1);
        assert_eq!(dpad_hat(decoded.buttons, GP_DPAD_UP, GP_DPAD_DOWN), 1);
    }
}
