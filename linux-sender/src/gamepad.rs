use crate::protocol::{
    GamepadStatePacket, RumblePacket, GP_BTN_A, GP_BTN_B, GP_BTN_BACK, GP_BTN_GUIDE, GP_BTN_LB,
    GP_BTN_LS, GP_BTN_RB, GP_BTN_RS, GP_BTN_START, GP_BTN_X, GP_BTN_Y, GP_DPAD_DOWN, GP_DPAD_LEFT,
    GP_DPAD_RIGHT, GP_DPAD_UP,
};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;

pub const MAX_GAMEPADS: usize = 4;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_ABS: u16 = 0x03;
const EV_FF: u16 = 0x15;
const EV_UINPUT: u16 = 0x0101;
const SYN_REPORT: u16 = 0x00;

const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;
const FF_RUMBLE: u16 = 0x50;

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

const UI_DEV_CREATE: libc::Ioctl = 0x5501 as libc::Ioctl;
const UI_DEV_DESTROY: libc::Ioctl = 0x5502 as libc::Ioctl;
const UI_DEV_SETUP: libc::Ioctl = 0x405c5503 as libc::Ioctl;
const UI_ABS_SETUP: libc::Ioctl = 0x401c5504 as libc::Ioctl;
const UI_SET_EVBIT: libc::Ioctl = 0x40045564 as libc::Ioctl;
const UI_SET_KEYBIT: libc::Ioctl = 0x40045565 as libc::Ioctl;
const UI_SET_ABSBIT: libc::Ioctl = 0x40045567 as libc::Ioctl;
const UI_SET_FFBIT: libc::Ioctl = 0x4004556b as libc::Ioctl;
const UI_BEGIN_FF_UPLOAD: libc::Ioctl = 0xc06855c8_u32 as libc::Ioctl;
const UI_END_FF_UPLOAD: libc::Ioctl = 0x406855c9 as libc::Ioctl;
const UI_BEGIN_FF_ERASE: libc::Ioctl = 0xc00c55ca_u32 as libc::Ioctl;
const UI_END_FF_ERASE: libc::Ioctl = 0x400c55cb as libc::Ioctl;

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
#[derive(Clone, Copy)]
struct InputEvent {
    time: libc::timeval,
    type_: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfTrigger {
    button: u16,
    interval: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfReplay {
    length: u16,
    delay: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct FfEffect {
    type_: u16,
    id: i16,
    direction: u16,
    trigger: FfTrigger,
    replay: FfReplay,
    _pad: u16,
    // Union payload (32 bytes on x86_64; for FF_RUMBLE: strong_magnitude u16, weak_magnitude u16)
    u: [u8; 32],
}

impl Default for FfEffect {
    fn default() -> Self {
        Self {
            type_: 0,
            id: 0,
            direction: 0,
            trigger: FfTrigger {
                button: 0,
                interval: 0,
            },
            replay: FfReplay {
                length: 0,
                delay: 0,
            },
            _pad: 0,
            u: [0u8; 32],
        }
    }
}

#[repr(C)]
struct UinputFfUpload {
    request_id: u32,
    retval: i32,
    effect: FfEffect,
    old: FfEffect,
}

#[repr(C)]
struct UinputFfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}

#[derive(Clone, Copy)]
struct StoredRumbleEffect {
    strong: u16,
    weak: u16,
    length_ms: u16,
}

/// Checks whether `/dev/uinput` is accessible for virtual gamepads & remote mouse/keyboard.
pub fn check_uinput_access() -> Result<(), String> {
    #[cfg(not(target_os = "linux"))]
    {
        return Err("uinput is only supported on Linux".to_string());
    }
    #[cfg(target_os = "linux")]
    {
        match OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/uinput")
        {
            Ok(_) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// Virtual Linux `/dev/uinput` Xbox 360 gamepad with Force Feedback (rumble) support.
/// Recognized natively by Steam, Proton, SDL2/SDL3, and Linux games.
pub struct VirtualGamepad {
    pad_id: u8,
    file: File,
    prev: GamepadStatePacket,
    effects: HashMap<i16, StoredRumbleEffect>,
}

impl VirtualGamepad {
    pub fn create(pad_id: u8) -> io::Result<Self> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = pad_id;
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "uinput virtual gamepad is only supported on Linux",
            ));
        }

        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let file = OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open("/dev/uinput")?;
            let fd = file.as_raw_fd();

            let ioctl_int = |req: libc::Ioctl, val: u16| -> io::Result<()> {
                let rc = unsafe { libc::ioctl(fd, req, val as libc::c_int) };
                if rc < 0 {
                    Err(io::Error::last_os_error())
                } else {
                    Ok(())
                }
            };

            ioctl_int(UI_SET_EVBIT, EV_KEY)?;
            ioctl_int(UI_SET_EVBIT, EV_ABS)?;
            ioctl_int(UI_SET_EVBIT, EV_FF)?;
            ioctl_int(UI_SET_FFBIT, FF_RUMBLE)?;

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
            let display_num = pad_id.saturating_add(1);
            let label_str = format!("LocalCast Virtual Xbox 360 Pad #{}", display_num);
            let label = label_str.as_bytes();
            let copy_len = label.len().min(79);
            name[..copy_len].copy_from_slice(&label[..copy_len]);
            let setup = UinputSetup {
                id: InputId {
                    bustype: BUS_USB,
                    vendor: 0x045e,  // Microsoft
                    product: 0x028e, // Xbox 360 Controller
                    version: 0x0110,
                },
                name,
                ff_effects_max: 4,
            };

            let rc = unsafe { libc::ioctl(fd, UI_DEV_SETUP, &setup) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }
            let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE) };
            if rc < 0 {
                return Err(io::Error::last_os_error());
            }

            log::info!(
                "Created Linux /dev/uinput virtual Xbox 360 gamepad #{} (rumble enabled)",
                display_num
            );
            Ok(Self {
                pad_id,
                file,
                prev: GamepadStatePacket {
                    pad_id,
                    ..Default::default()
                },
                effects: HashMap::new(),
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

    /// Non-blocking poll for Linux game Force Feedback (rumble) requests on `/dev/uinput`.
    pub fn poll_rumble(&mut self) -> Vec<RumblePacket> {
        let mut out = Vec::new();
        #[cfg(target_os = "linux")]
        {
            let ev_size = std::mem::size_of::<InputEvent>();
            let mut buf = [0u8; 64];
            let fd = self.file.as_raw_fd();

            loop {
                match self.file.read(&mut buf[..ev_size]) {
                    Ok(n) if n == ev_size => {
                        let ev =
                            unsafe { std::ptr::read_unaligned(buf.as_ptr() as *const InputEvent) };
                        if ev.type_ == EV_UINPUT && ev.code == UI_FF_UPLOAD {
                            let mut upload = UinputFfUpload {
                                request_id: ev.value as u32,
                                retval: 0,
                                effect: FfEffect::default(),
                                old: FfEffect::default(),
                            };
                            if unsafe { libc::ioctl(fd, UI_BEGIN_FF_UPLOAD, &mut upload) } == 0 {
                                if upload.effect.type_ == FF_RUMBLE {
                                    let strong = u16::from_ne_bytes([
                                        upload.effect.u[0],
                                        upload.effect.u[1],
                                    ]);
                                    let weak = u16::from_ne_bytes([
                                        upload.effect.u[2],
                                        upload.effect.u[3],
                                    ]);
                                    let length_ms = upload.effect.replay.length;
                                    self.effects.insert(
                                        upload.effect.id,
                                        StoredRumbleEffect {
                                            strong,
                                            weak,
                                            length_ms,
                                        },
                                    );
                                }
                                upload.retval = 0;
                                unsafe {
                                    let _ = libc::ioctl(fd, UI_END_FF_UPLOAD, &mut upload);
                                }
                            }
                        } else if ev.type_ == EV_UINPUT && ev.code == UI_FF_ERASE {
                            let mut erase = UinputFfErase {
                                request_id: ev.value as u32,
                                retval: 0,
                                effect_id: 0,
                            };
                            if unsafe { libc::ioctl(fd, UI_BEGIN_FF_ERASE, &mut erase) } == 0 {
                                self.effects.remove(&(erase.effect_id as i16));
                                erase.retval = 0;
                                unsafe {
                                    let _ = libc::ioctl(fd, UI_END_FF_ERASE, &mut erase);
                                }
                            }
                        } else if ev.type_ == EV_FF {
                            let effect_id = ev.code as i16;
                            if ev.value > 0 {
                                if let Some(eff) = self.effects.get(&effect_id) {
                                    out.push(RumblePacket {
                                        pad_id: self.pad_id,
                                        strong_magnitude: eff.strong,
                                        weak_magnitude: eff.weak,
                                        duration_ms: eff.length_ms,
                                    });
                                }
                            } else if self.effects.contains_key(&effect_id) {
                                out.push(RumblePacket {
                                    pad_id: self.pad_id,
                                    strong_magnitude: 0,
                                    weak_magnitude: 0,
                                    duration_ms: 0,
                                });
                            }
                        }
                    }
                    _ => break,
                }
            }
        }
        out
    }
}

impl Drop for VirtualGamepad {
    fn drop(&mut self) {
        let _ = self.apply_state(GamepadStatePacket {
            pad_id: self.pad_id,
            ..Default::default()
        });
        #[cfg(target_os = "linux")]
        unsafe {
            let _ = libc::ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
        log::info!(
            "Destroyed virtual Xbox 360 gamepad #{}",
            self.pad_id.saturating_add(1)
        );
    }
}

/// Manages up to 4 simultaneous virtual Xbox 360 controllers for local couch co-op.
pub struct GamepadManager {
    pads: [Option<VirtualGamepad>; MAX_GAMEPADS],
    init_failed: bool,
}

impl GamepadManager {
    pub fn new() -> Self {
        Self {
            pads: [None, None, None, None],
            init_failed: false,
        }
    }

    pub fn active_count(&self) -> u8 {
        self.pads.iter().filter(|p| p.is_some()).count() as u8
    }

    pub fn apply_state(&mut self, state: GamepadStatePacket) -> Result<u8, String> {
        let idx = state.pad_id as usize;
        if idx >= MAX_GAMEPADS {
            return Ok(self.active_count());
        }
        if self.pads[idx].is_none() {
            if self.init_failed {
                return Err("uinput unavailable".to_string());
            }
            match VirtualGamepad::create(idx as u8) {
                Ok(pad) => {
                    self.pads[idx] = Some(pad);
                }
                Err(e) => {
                    self.init_failed = true;
                    return Err(format!(
                        "Virtual gamepad (/dev/uinput) unavailable: {} (try: sudo usermod -aG input $USER)",
                        e
                    ));
                }
            }
        }
        if let Some(ref mut pad) = self.pads[idx] {
            if let Err(e) = pad.apply_state(state) {
                log::warn!("Virtual gamepad #{} write warning: {}", idx + 1, e);
            }
        }
        Ok(self.active_count())
    }

    pub fn poll_all_rumble(&mut self) -> Vec<RumblePacket> {
        let mut events = Vec::new();
        for pad in self.pads.iter_mut().flatten() {
            events.extend(pad.poll_rumble());
        }
        events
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
        assert_eq!(std::mem::size_of::<FfEffect>(), 48);
        assert_eq!(std::mem::size_of::<UinputFfUpload>(), 104);
        assert_eq!(std::mem::size_of::<UinputFfErase>(), 12);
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
            pad_id: 2,
        };
        let encoded = pkt.encode();
        let decoded = GamepadStatePacket::decode(&encoded).unwrap();
        assert_eq!(decoded, pkt);
        assert_eq!(dpad_hat(decoded.buttons, GP_DPAD_LEFT, GP_DPAD_RIGHT), -1);
        assert_eq!(dpad_hat(decoded.buttons, GP_DPAD_UP, GP_DPAD_DOWN), 1);
    }
}
