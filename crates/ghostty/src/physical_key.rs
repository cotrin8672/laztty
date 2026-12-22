pub use laztty_terminal_api::PhysicalKey;
use libghostty_vt::key::Key;

macro_rules! native_keys {
    ($($name:ident = $code:literal => $key:ident $(/ $gui:ident)?),+ $(,)?) => {
        pub(crate) fn native(key: PhysicalKey) -> Option<Key> {
            match key.code() {
                $($code => Some(Key::$key),)+
                _ => None,
            }
        }

        #[cfg(test)]
        const ALL_KEYS: &[PhysicalKey] = &[$(PhysicalKey::$name),+];
    };
}

laztty_terminal_api::for_each_physical_key!(native_keys);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_v1_code_maps_to_the_upstream_key_with_the_same_number() {
        assert_eq!(ALL_KEYS.len(), 176);
        for (code, key) in ALL_KEYS.iter().enumerate() {
            assert_eq!(key.code() as usize, code);
            let native = native(*key).expect("v1 key");
            assert_eq!(native as i32, code as i32, "{native:?}");
            assert_eq!(Key::try_from(code as i32).ok(), Some(native));
        }
        assert_eq!(native(PhysicalKey::from_code(176)), None);
        assert_eq!(native(PhysicalKey::from_code(u32::MAX)), None);
    }
}
