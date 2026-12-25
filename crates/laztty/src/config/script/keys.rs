use anyhow::{Result, bail, ensure};

pub(super) type Chord = (String, u8);

const SHIFT: u8 = 1;
const ALT: u8 = 2;
const CTRL: u8 = 4;
const SUPER: u8 = 8;

fn modifier_mask(byte: u8) -> Option<u8> {
    match byte {
        b's' => Some(SHIFT),
        b'a' | b'm' => Some(ALT),
        b'c' => Some(CTRL),
        b'd' => Some(SUPER),
        _ => None,
    }
}

fn named_key(word: &str) -> Option<String> {
    let named = match word {
        "cr" => "cr",
        "esc" => "esc",
        "bs" => "bs",
        "del" => "del",
        "tab" => "tab",
        "space" => " ",
        "up" => "up",
        "down" => "down",
        "left" => "left",
        "right" => "right",
        "home" => "home",
        "end" => "end",
        "pageup" => "pageup",
        "pagedown" => "pagedown",
        "insert" => "insert",
        "lt" => "<",
        "bslash" => "\\",
        "bar" => "|",
        _ => {
            let suffix = word.strip_prefix('f')?;
            if suffix.is_empty()
                || !suffix.bytes().all(|byte| byte.is_ascii_digit())
                || suffix.starts_with('0')
            {
                return None;
            }
            let number = suffix.parse::<u8>().ok()?;
            return (1..=24).contains(&number).then(|| format!("f{number}"));
        }
    };
    Some(named.to_owned())
}

/// Parses the `<...>` key notation shared by keymap left sides, leader expansion and string RHS.
pub(super) fn parse_sequence(text: &str, leader: Option<&Chord>) -> Result<Vec<Chord>> {
    ensure!(!text.is_empty(), "expected a non-empty key sequence");
    let mut result = Vec::new();
    let mut index = 0;
    while index < text.len() {
        if text.as_bytes()[index] != b'<' {
            let ch = text[index..].chars().next().expect("valid boundary");
            let end = index + ch.len_utf8();
            if ch.is_ascii_uppercase() {
                result.push((ch.to_ascii_lowercase().to_string(), SHIFT));
            } else {
                result.push((text[index..end].to_owned(), 0));
            }
            index = end;
            continue;
        }
        let Some(offset) = text[index + 1..].find('>') else {
            bail!("unterminated key notation");
        };
        let last = index + 1 + offset;
        let mut word = text[index + 1..last].to_ascii_lowercase();
        index = last + 1;
        if word == "leader" {
            let leader = leader.ok_or_else(|| anyhow::anyhow!("<leader> cannot occur here"))?;
            result.push(leader.clone());
            continue;
        }
        let mut mask = 0;
        while word.len() > 1 && word.as_bytes().get(1) == Some(&b'-') {
            let flag = modifier_mask(word.as_bytes()[0])
                .ok_or_else(|| anyhow::anyhow!("invalid key modifier: {word}"))?;
            ensure!(mask & flag == 0, "duplicate key modifier: {word}");
            mask |= flag;
            word = word[2..].to_owned();
        }
        let key = if let Some(named) = named_key(&word) {
            named
        } else if word.len() == 1 {
            word.clone()
        } else {
            bail!("unknown key: {word}");
        };
        result.push((key, mask));
    }
    Ok(result)
}

fn escape_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "cr" => "\r",
        "esc" => "\x1b",
        "bs" => "\x7f",
        "del" => "\x1b[3~",
        "tab" => "\t",
        "up" => "\x1b[A",
        "down" => "\x1b[B",
        "right" => "\x1b[C",
        "left" => "\x1b[D",
        "home" => "\x1b[H",
        "end" => "\x1b[F",
        "pageup" => "\x1b[5~",
        "pagedown" => "\x1b[6~",
        "insert" => "\x1b[2~",
        _ => return None,
    })
}

fn function_key(number: u8) -> Option<&'static str> {
    Some(match number {
        1 => "\x1b[11~",
        2 => "\x1b[12~",
        3 => "\x1b[13~",
        4 => "\x1b[14~",
        5 => "\x1b[15~",
        6 => "\x1b[17~",
        7 => "\x1b[18~",
        8 => "\x1b[19~",
        9 => "\x1b[20~",
        10 => "\x1b[21~",
        11 => "\x1b[23~",
        12 => "\x1b[24~",
        13 => "\x1b[25~",
        14 => "\x1b[26~",
        15 => "\x1b[28~",
        16 => "\x1b[29~",
        17 => "\x1b[31~",
        18 => "\x1b[32~",
        19 => "\x1b[33~",
        20 => "\x1b[34~",
        21 => "\x1b[42~",
        22 => "\x1b[43~",
        23 => "\x1b[44~",
        24 => "\x1b[45~",
        _ => return None,
    })
}

fn first_codepoint(value: &str) -> u32 {
    value.chars().next().map_or(0, u32::from)
}

fn format_extended(codepoint: u32, flag: u8) -> String {
    format!("\x1b[{codepoint};{flag}u")
}

fn ctrl_key(shifted: &str, flag: u8) -> Result<String, anyhow::Error> {
    let upper = shifted.to_ascii_uppercase();
    let byte = upper.as_bytes().first().copied().unwrap_or(0);
    if shifted.len() != 1 || !(byte == 32 || (64..=95).contains(&byte) || byte == 63) {
        return Ok(format_extended(first_codepoint(shifted), flag));
    }
    let byte = if byte == 63 { 127 } else { byte & 31 };
    Ok(char::from(byte).to_string())
}

/// Converts one logical key chord to the bytes sent to the pane.
pub(super) fn key_bytes(chord: &Chord) -> Result<String> {
    let (key, mask) = chord;
    let flag = 1 + (mask & SHIFT) + (mask & ALT) + (mask & CTRL) + (mask & SUPER);
    if key == "tab" && *mask == SHIFT {
        return Ok("\x1b[Z".into());
    }
    let function = key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok());
    if let Some(number @ 1..=4) = function {
        let tail = char::from(79 + number);
        return Ok(if *mask == 0 {
            format!("\x1bO{tail}")
        } else {
            format!("\x1b[1;{flag}{tail}")
        });
    }
    let base = function
        .and_then(function_key)
        .or_else(|| escape_key(key))
        .map(str::to_owned);
    if let Some(sequence) = &base
        && sequence.starts_with("\x1b[")
    {
        if *mask == 0 {
            return Ok(sequence.clone());
        }
        let rest = &sequence[2..];
        let digits = rest
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        let param = &rest[..digits];
        let final_char = &rest[digits..];
        return Ok(format!(
            "\x1b[{};{flag}{final_char}",
            if param.is_empty() { "1" } else { param }
        ));
    }
    let ambiguous = key.chars().count() == 1
        && key
            .chars()
            .next()
            .is_some_and(|ch| ch.is_ascii_digit() || ch.is_ascii_punctuation());
    ensure!(
        mask & SHIFT == 0 || !ambiguous,
        "ambiguous shifted symbol in key string: use the resulting character literally"
    );
    let mut value = base.unwrap_or_else(|| key.clone());
    if mask & SUPER != 0 {
        return Ok(format_extended(first_codepoint(&value), flag));
    }
    if mask & SHIFT != 0 {
        value = value.to_ascii_uppercase();
    }
    if mask & CTRL != 0 {
        value = ctrl_key(&value, flag)?;
    }
    if mask & ALT != 0 {
        Ok(format!("\x1b{value}"))
    } else {
        Ok(value)
    }
}

pub(super) fn sequence_bytes(sequence: &[Chord]) -> Result<String> {
    let mut output = String::new();
    for chord in sequence {
        output.push_str(&key_bytes(chord)?);
    }
    Ok(output)
}
