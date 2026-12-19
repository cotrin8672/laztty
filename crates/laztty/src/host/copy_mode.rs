use laztty_terminal_api::Modifiers;
use laztty_terminal_api::{CopyCommand, CopyMotion::*};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;

pub(crate) fn character(c: char) -> Option<CopyCommand> {
    use CopyCommand::*;
    Some(match c {
        'h' => Motion(Left),
        'j' => Motion(Down),
        'k' => Motion(Up),
        'l' => Motion(Right),
        'H' => Motion(High),
        'M' => Motion(Middle),
        'L' => Motion(Low),
        'b' => Motion(SemanticLeft),
        'w' => Motion(SemanticRight),
        'e' => Motion(SemanticRightEnd),
        '^' => Motion(FirstOccupied),
        '$' => EndOfContent,
        '0' => StartOfLine,
        'g' => HistoryTop,
        'G' => HistoryBottom,
        'v' | ' ' => CellSelection,
        'V' => LineSelection,
        'f' => StartJump {
            forward: true,
            before: false,
        },
        'F' => StartJump {
            forward: false,
            before: false,
        },
        't' => StartJump {
            forward: true,
            before: true,
        },
        'T' => StartJump {
            forward: false,
            before: true,
        },
        ';' => RepeatJump { reverse: false },
        ',' => RepeatJump { reverse: true },
        'o' => OtherEnd { horizontal: false },
        'O' => OtherEnd { horizontal: true },
        _ => return None,
    })
}

pub(crate) fn cancels_jump(vk: u16, mods: Modifiers) -> bool {
    mods.ctrl
        || mods.alt
        || matches!(
            vk,
            VK_ESCAPE
                | VK_RETURN
                | VK_TAB
                | VK_BACK
                | VK_LEFT
                | VK_RIGHT
                | VK_UP
                | VK_DOWN
                | VK_HOME
                | VK_END
                | VK_PRIOR
                | VK_NEXT
                | VK_INSERT
                | VK_DELETE
        )
        || (VK_F1..=VK_F24).contains(&vk)
}

pub(crate) fn navigation(vk: u16, mods: Modifiers) -> Option<CopyCommand> {
    use CopyCommand::*;
    let plain = !mods.ctrl && !mods.alt && !mods.shift;
    let ctrl = mods.ctrl && !mods.alt && !mods.shift;
    let alt = mods.alt && !mods.ctrl && !mods.shift;
    Some(match vk {
        VK_LEFT if plain => Motion(Left),
        VK_RIGHT if plain => Motion(Right),
        VK_UP if plain => Motion(Up),
        VK_DOWN if plain => Motion(Down),
        VK_HOME if plain => StartOfLine,
        VK_END if plain => EndOfContent,
        VK_RETURN if plain => NextLine,
        VK_PRIOR if plain => Page(-2),
        VK_NEXT if plain => Page(2),
        VK_TAB if !mods.ctrl && !mods.alt => Motion(if mods.shift {
            SemanticLeft
        } else {
            SemanticRight
        }),
        VK_LEFT | 0x42 if alt => Motion(SemanticLeft),
        VK_RIGHT | 0x46 if alt => Motion(SemanticRight),
        0x4d if alt => Motion(FirstOccupied),
        0x42 if ctrl => Page(-2),
        0x46 if ctrl => Page(2),
        0x55 if ctrl => Page(-1),
        0x44 if ctrl => Page(1),
        0x56 if ctrl => BlockSelection,
        // Translate printable keys using the current Windows keyboard layout.
        _ => return None,
    })
}
