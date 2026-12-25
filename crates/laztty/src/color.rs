use anyhow::{Result, ensure};
use laztty_terminal_api::Rgb;

pub(crate) fn parse_rgb(s: &str) -> Result<Rgb> {
    ensure!(
        s.len() == 7 && s.starts_with('#') && s[1..].bytes().all(|c| c.is_ascii_hexdigit()),
        "invalid color {s:?}, expected #RRGGBB"
    );
    let n = u32::from_str_radix(&s[1..], 16)?;
    Ok(Rgb {
        r: (n >> 16) as u8,
        g: (n >> 8) as u8,
        b: n as u8,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_rgb_format_is_shared_by_config_and_control() {
        for color in ["#000000", "#aBcDeF", "#FFFFFF"] {
            assert!(parse_rgb(color).is_ok());
        }
        assert_eq!(
            parse_rgb("#aBcDeF").unwrap(),
            Rgb {
                r: 0xab,
                g: 0xcd,
                b: 0xef
            }
        );
        for color in [
            "",
            "red",
            "123456",
            "#123",
            "#12345678",
            "#a1zz00",
            "#12345 ",
            "#日本語",
            "#12\0aaa",
        ] {
            assert!(parse_rgb(color).is_err(), "{color:?}");
        }
    }
}
