use super::*;
use laztty_core::{CopyCommand, CopyMotion::*};

pub(super) fn character(c: char) -> Option<CopyCommand> {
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
        _ => return None,
    })
}

impl Host {
    pub(super) fn copy_key(&mut self, vk: u16, mods: Modifiers, repeats: usize) -> bool {
        use CopyCommand::*;
        let plain = !mods.ctrl && !mods.alt && !mods.shift;
        let ctrl = mods.ctrl && !mods.alt && !mods.shift;
        let alt = mods.alt && !mods.ctrl && !mods.shift;
        let yank = plain && vk == u16::from(b'Y');
        if yank || plain && matches!(vk, VK_ESCAPE | 0x51) || ctrl && matches!(vk, 0x43 | 0x47) {
            if yank {
                self.copy();
            }
            self.copy_mode = false;
            self.copy_exit_key = Some(vk);
            self.session.copy_command(Close);
            return true;
        }
        let command = match vk {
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
            _ => return mods.ctrl || mods.alt,
        };
        for _ in 0..repeats {
            self.session.copy_command(command);
        }
        true
    }
}
