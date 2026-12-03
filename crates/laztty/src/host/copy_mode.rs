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

impl Host {
    pub(super) fn copy_character(&mut self, c: char, repeats: usize) {
        if self.session.copy_jump_target(c) {
            return;
        }
        if let Some(command) = character(c) {
            for _ in 0..repeats {
                self.session.copy_command(command);
            }
        }
    }

    pub(super) fn copy_key(&mut self, vk: u16, mods: Modifiers, repeats: usize) -> bool {
        use CopyCommand::*;
        if self.session.copy_jump_pending() {
            let non_text = mods.ctrl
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
                || (VK_F1..=VK_F24).contains(&vk);
            if non_text {
                self.session.copy_command(CancelJump);
                return true;
            }
            return false;
        }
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
