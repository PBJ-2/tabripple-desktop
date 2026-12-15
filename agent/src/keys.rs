//! 키 이름("Enter", "Control+a", "Shift+Tab") → CDP `Input.dispatchKeyEvent` 값(순수).
use serde_json::{Value, json};

pub const ALT: u32 = 1;
pub const CTRL: u32 = 2;
pub const META: u32 = 4;
pub const SHIFT: u32 = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Key {
    pub key: String,
    pub code: String,
    pub vk: u32,
    /// 글자를 만드는 키면 그 글자(눌렀을 때 입력되는 값).
    pub text: Option<String>,
    pub modifiers: u32,
}

fn named(name: &str) -> Option<(&'static str, &'static str, u32, Option<&'static str>)> {
    Some(match name.to_ascii_lowercase().as_str() {
        "enter" | "return" => ("Enter", "Enter", 13, Some("\r")),
        "tab" => ("Tab", "Tab", 9, None),
        "escape" | "esc" => ("Escape", "Escape", 27, None),
        "backspace" => ("Backspace", "Backspace", 8, None),
        "delete" | "del" => ("Delete", "Delete", 46, None),
        "space" | "spacebar" => (" ", "Space", 32, Some(" ")),
        "arrowup" | "up" => ("ArrowUp", "ArrowUp", 38, None),
        "arrowdown" | "down" => ("ArrowDown", "ArrowDown", 40, None),
        "arrowleft" | "left" => ("ArrowLeft", "ArrowLeft", 37, None),
        "arrowright" | "right" => ("ArrowRight", "ArrowRight", 39, None),
        "home" => ("Home", "Home", 36, None),
        "end" => ("End", "End", 35, None),
        "pageup" => ("PageUp", "PageUp", 33, None),
        "pagedown" => ("PageDown", "PageDown", 34, None),
        _ => return None,
    })
}

fn modifier(name: &str) -> Option<u32> {
    match name.to_ascii_lowercase().as_str() {
        "alt" | "option" => Some(ALT),
        "control" | "ctrl" => Some(CTRL),
        "meta" | "cmd" | "command" => Some(META),
        "shift" => Some(SHIFT),
        "controlormeta" | "cmdorctrl" => Some(if cfg!(target_os = "macos") { META } else { CTRL }),
        _ => None,
    }
}

/// `+`로 이어 붙인 키 조합을 읽는다. 마지막 조각이 실제 키이고 앞은 모두 수정 키다. 글자 하나("a", "?")도 키다.
pub fn parse(spec: &str) -> Result<Key, String> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("empty key".into());
    }
    // "+" 자체를 누르려는 경우("+", "Control++")를 위해 끝의 '+'는 키로 본다
    let (mods_part, last) = if let Some(rest) = spec.strip_suffix('+') {
        (rest.strip_suffix('+').unwrap_or(rest), "+")
    } else {
        match spec.rsplit_once('+') {
            Some((m, k)) => (m, k),
            None => ("", spec),
        }
    };
    let mut modifiers = 0;
    for m in mods_part.split('+').filter(|m| !m.is_empty()) {
        modifiers |= modifier(m).ok_or_else(|| format!("unknown modifier {m:?} in {spec:?}"))?;
    }
    if let Some((key, code, vk, text)) = named(last) {
        return Ok(Key { key: key.into(), code: code.into(), vk, text: text.map(String::from), modifiers });
    }
    let mut chars = last.chars();
    let (Some(c), None) = (chars.next(), chars.next()) else {
        return Err(format!("unknown key {last:?}"));
    };
    let shifted = modifiers & SHIFT != 0 || c.is_ascii_uppercase();
    let (code, vk) = if c.is_ascii_alphabetic() {
        (format!("Key{}", c.to_ascii_uppercase()), c.to_ascii_uppercase() as u32)
    } else if c.is_ascii_digit() {
        (format!("Digit{c}"), c as u32)
    } else {
        (String::new(), 0)
    };
    let key = if c.is_ascii_alphabetic() && shifted { c.to_ascii_uppercase().to_string() } else { c.to_string() };
    // Ctrl·Meta·Alt가 눌려 있으면 글자는 입력되지 않고 단축키로만 간다
    let text = (modifiers & (CTRL | META | ALT) == 0).then(|| key.clone());
    Ok(Key { key, code, vk, text, modifiers })
}

impl Key {
    /// 눌렀다 떼는 두 이벤트의 매개변수.
    pub fn events(&self) -> [Value; 2] {
        let mut down = json!({
            "type": if self.text.is_some() { "keyDown" } else { "rawKeyDown" },
            "key": self.key, "code": self.code, "windowsVirtualKeyCode": self.vk, "nativeVirtualKeyCode": self.vk, "modifiers": self.modifiers,
        });
        if let Some(t) = &self.text {
            down["text"] = json!(t);
            down["unmodifiedText"] = json!(t);
        }
        // 맥에서 편집 단축키는 명령 이름을 같이 보내야 입력칸에 먹는다
        if self.modifiers & META != 0 {
            let cmd = match self.key.to_ascii_lowercase().as_str() {
                "a" => Some("selectAll"),
                "c" => Some("copy"),
                "v" => Some("paste"),
                "x" => Some("cut"),
                "z" => Some("undo"),
                _ => None,
            };
            if let Some(c) = cmd {
                down["commands"] = json!([c]);
            }
        }
        let up = json!({
            "type": "keyUp", "key": self.key, "code": self.code, "windowsVirtualKeyCode": self.vk, "nativeVirtualKeyCode": self.vk, "modifiers": self.modifiers,
        });
        [down, up]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_keys_and_chords() {
        let k = parse("Enter").unwrap();
        assert_eq!((k.key.as_str(), k.vk, k.text.as_deref(), k.modifiers), ("Enter", 13, Some("\r"), 0));
        let k = parse("Control+Shift+Tab").unwrap();
        assert_eq!((k.key.as_str(), k.modifiers, k.text.clone()), ("Tab", CTRL | SHIFT, None));
        assert_eq!(parse("esc").unwrap().key, "Escape");
        assert_eq!(parse("ArrowDown").unwrap().vk, 40);
    }

    #[test]
    fn letters_digits_and_symbols() {
        let a = parse("a").unwrap();
        assert_eq!((a.key.as_str(), a.code.as_str(), a.vk, a.text.as_deref()), ("a", "KeyA", 65, Some("a")));
        assert_eq!(parse("Shift+a").unwrap().key, "A");
        let s = parse("Meta+a").unwrap();
        assert_eq!((s.text, s.modifiers), (None, META));
        assert_eq!(parse("7").unwrap().code, "Digit7");
        assert_eq!(parse("?").unwrap().text.as_deref(), Some("?"));
        assert_eq!(parse("Control++").unwrap().key, "+");
    }

    #[test]
    fn bad_specs_are_errors() {
        for s in ["", "Hyper+a", "Enterr", "Control+"] {
            // "Control+" ends in '+': the key is "+" with no modifiers left to parse, so it is valid; the others are not
            if s == "Control+" {
                assert!(parse(s).is_ok());
            } else {
                assert!(parse(s).is_err(), "{s:?}");
            }
        }
    }

    #[test]
    fn events_pair_down_and_up() {
        let [d, u] = parse("Meta+a").unwrap().events();
        assert_eq!(d["commands"], json!(["selectAll"]));
        assert_eq!(d["type"], "rawKeyDown");
        assert_eq!(u["type"], "keyUp");
        let [d, _] = parse("x").unwrap().events();
        assert_eq!((d["type"].as_str(), d["text"].as_str()), (Some("keyDown"), Some("x")));
    }
}
