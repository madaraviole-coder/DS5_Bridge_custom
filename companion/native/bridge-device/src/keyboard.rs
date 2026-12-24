use crate::transport::write_line;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::io::{self, BufRead};
use std::mem::size_of;
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyboardLayout, MapVirtualKeyExW, SendInput, HKL, INPUT, INPUT_0, INPUT_KEYBOARD,
    KEYBDINPUT, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC_EX, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

const MAX_WAITING_TAPS: usize = 4;
const MIN_HOLD: Duration = Duration::from_millis(20);
const HOLD: Duration = Duration::from_millis(60);
const MODIFIER_DELAY: Duration = Duration::from_millis(20);

#[derive(Default)]
struct Queue {
    waiting: VecDeque<Tap>,
    closed: bool,
}

#[derive(Default)]
struct Keyboard {
    queue: Mutex<Queue>,
    changed: Condvar,
}

struct Tap {
    id: i32,
    modifiers: Vec<u16>,
    keys: Vec<u16>,
}

impl Tap {
    fn parse(id: i32, keys: &Value) -> Result<Self, &'static str> {
        let invalid = "A shortcut needs one to four valid keys.";
        let mut distinct = Vec::new();
        for raw in keys.as_array().ok_or(invalid)? {
            let key = raw
                .as_u64()
                .filter(|key| (1..=0xfe).contains(key))
                .ok_or(invalid)? as u16;
            if !distinct.contains(&key) {
                distinct.push(key);
            }
        }
        if !(1..=4).contains(&distinct.len()) {
            return Err(invalid);
        }
        let (mut modifiers, keys): (Vec<_>, Vec<_>) = distinct
            .into_iter()
            .partition(|key| matches!(key, 0x10..=0x12 | 0x5b..=0x5c | 0xa0..=0xa5));
        for key in &mut modifiers {
            *key = match *key {
                0x10 => 0xa0, // Shift
                0x11 => 0xa2, // Control
                0x12 => 0xa4, // Alt
                other => other,
            };
        }
        Ok(Self {
            id,
            modifiers,
            keys,
        })
    }
}

pub fn serve(input: &mut impl BufRead) -> io::Result<()> {
    let keyboard = Keyboard::default();
    thread::scope(|scope| {
        let worker = scope.spawn(|| keyboard.run());
        let result = read_commands(input, &keyboard);
        {
            let mut queue = keyboard.queue.lock().unwrap();
            queue.closed = true;
            keyboard.changed.notify_one();
        }
        // Release keys from the active tap before allowing the helper to exit.
        let worker_result = worker
            .join()
            .map_err(|_| io::Error::other("Keyboard worker failed."))?;
        let close_id = result?;
        worker_result?;
        if let Some(id) = close_id {
            respond(id, Ok(()))?;
        }
        Ok(())
    })
}

fn read_commands(input: &mut impl BufRead, keyboard: &Keyboard) -> io::Result<Option<i32>> {
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let command: Value = match serde_json::from_str(&line) {
            Ok(command) => command,
            Err(_) => {
                respond(0, Err("Invalid keyboard command."))?;
                continue;
            }
        };
        let Ok(id) = serde_json::from_value::<i32>(command["id"].clone()) else {
            respond(0, Err("Invalid keyboard request ID."))?;
            continue;
        };
        match command["op"].as_str() {
            Some("tap") => match Tap::parse(id, &command["keys"]) {
                Ok(tap) => keyboard.enqueue(tap)?,
                Err(error) => respond(id, Err(error))?,
            },
            Some("close") => return Ok(Some(id)),
            op => respond(
                id,
                Err(&format!("Unknown operation '{}'.", op.unwrap_or_default())),
            )?,
        }
    }
    Ok(None)
}

fn respond(id: i32, result: Result<(), &str>) -> io::Result<()> {
    let response = match result {
        Ok(()) => json!({"id": id, "ok": true}),
        Err(error) => json!({"id": id, "ok": false, "error": error}),
    };
    write_line(&mut io::stdout().lock(), &response)
}

impl Keyboard {
    fn enqueue(&self, tap: Tap) -> io::Result<()> {
        let replaced = {
            let mut queue = self.queue.lock().unwrap();
            let replaced = if queue.waiting.len() == MAX_WAITING_TAPS {
                queue.waiting.pop_front()
            } else {
                None
            };
            queue.waiting.push_back(tap);
            self.changed.notify_one();
            replaced
        };
        if let Some(oldest) = replaced {
            respond(oldest.id, Err("Too many shortcuts were waiting."))?;
        }
        Ok(())
    }

    fn run(&self) -> io::Result<()> {
        loop {
            let tap = {
                let queue = self.queue.lock().unwrap();
                let mut queue = self
                    .changed
                    .wait_while(queue, |state| !state.closed && state.waiting.is_empty())
                    .unwrap();
                if queue.closed {
                    return Ok(());
                }
                queue.waiting.pop_front().unwrap()
            };
            respond(tap.id, self.type_tap(tap))?;
        }
    }

    fn type_tap(&self, tap: Tap) -> Result<(), &'static str> {
        let layout = foreground_keyboard_layout();
        let modifiers: Vec<_> = tap
            .modifiers
            .into_iter()
            .map(|key| input_for(key, layout))
            .collect();
        let keys: Vec<_> = tap
            .keys
            .into_iter()
            .map(|key| input_for(key, layout))
            .collect();

        let press = (|| {
            send(&modifiers)?;
            if !modifiers.is_empty() && !keys.is_empty() {
                thread::sleep(MODIFIER_DELAY);
            }
            send(&keys)?;
            thread::sleep(MIN_HOLD);
            let queue = self.queue.lock().unwrap();
            drop(
                self.changed
                    .wait_timeout_while(queue, HOLD - MIN_HOLD, |state| {
                        !state.closed && state.waiting.is_empty()
                    })
                    .unwrap(),
            );
            Ok(())
        })();

        let has_keys_and_modifiers = !keys.is_empty() && !modifiers.is_empty();
        let release_keys = release(keys);
        if has_keys_and_modifiers {
            thread::sleep(MODIFIER_DELAY);
        }
        let release_modifiers = release(modifiers);
        press.and(release_keys).and(release_modifiers)
    }
}

fn foreground_keyboard_layout() -> HKL {
    unsafe {
        let window = GetForegroundWindow();
        let thread = if window.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(window, None)
        };
        GetKeyboardLayout(thread)
    }
}

fn input_for(key: u16, layout: HKL) -> INPUT {
    let scan = unsafe { MapVirtualKeyExW(u32::from(key), MAPVK_VK_TO_VSC_EX, layout) };
    let extended = matches!(scan & 0xff00, 0xe000 | 0xe100)
        || matches!(key, 0x21..=0x28 | 0x2c..=0x2e | 0x5b..=0x5d | 0x6f | 0x90 | 0xa3 | 0xa5 | 0xa6..=0xb7);
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key),
                wScan: (scan & 0xff) as u16,
                dwFlags: if extended {
                    KEYEVENTF_EXTENDEDKEY
                } else {
                    Default::default()
                },
                ..Default::default()
            },
        },
    }
}

fn send(inputs: &[INPUT]) -> Result<(), &'static str> {
    if inputs.is_empty() {
        return Ok(());
    }
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        return Err("Windows blocked the key press.");
    }
    Ok(())
}

fn release(mut inputs: Vec<INPUT>) -> Result<(), &'static str> {
    inputs.reverse();
    for input in &mut inputs {
        // All entries were created as keyboard events by input_for.
        unsafe { input.Anonymous.ki.dwFlags |= KEYEVENTF_KEYUP };
    }
    send(&inputs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separates_modifiers_and_keeps_key_order() {
        let tap = Tap::parse(7, &json!([0x42, 0x11, 0xa5, 0x41, 0x42])).unwrap();
        assert_eq!(tap.id, 7);
        assert_eq!(tap.modifiers, [0xa2, 0xa5]);
        assert_eq!(tap.keys, [0x42, 0x41]);
        for invalid in [json!([]), json!([0]), json!([255]), json!([1, 2, 3, 4, 5])] {
            assert!(Tap::parse(1, &invalid).is_err());
        }
    }
}
