use serde::{
    Deserialize, Deserializer, Serialize,
    de::{Error, IgnoredAny, SeqAccess, Visitor},
};
use std::{fmt, marker::PhantomData};

#[derive(Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub(super) struct BoundedVec<T, const LIMIT: usize>(pub(super) Vec<T>);

impl<'de, T: Deserialize<'de>, const LIMIT: usize> Deserialize<'de> for BoundedVec<T, LIMIT> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct BoundedSequence<T, const LIMIT: usize>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const LIMIT: usize> Visitor<'de> for BoundedSequence<T, LIMIT> {
            type Value = BoundedVec<T, LIMIT>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "at most {LIMIT} elements")
            }

            fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self::Value, S::Error> {
                if let Some(len) = seq.size_hint()
                    && len > LIMIT
                {
                    return Err(S::Error::invalid_length(len, &self));
                }
                let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(4096));
                while items.len() < LIMIT {
                    let Some(item) = seq.next_element()? else {
                        return Ok(BoundedVec(items));
                    };
                    items.push(item);
                }
                if seq.next_element::<IgnoredAny>()?.is_some() {
                    return Err(S::Error::invalid_length(LIMIT + 1, &self));
                }
                Ok(BoundedVec(items))
            }
        }

        deserializer.deserialize_seq(BoundedSequence(PhantomData))
    }
}

#[derive(Serialize, PartialEq, Eq)]
#[serde(transparent)]
pub(super) struct BoundedText<const LIMIT: usize>(pub(super) String);

impl<'de, const LIMIT: usize> Deserialize<'de> for BoundedText<LIMIT> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TextVisitor<const LIMIT: usize>;
        impl<const LIMIT: usize> Visitor<'_> for TextVisitor<LIMIT> {
            type Value = BoundedText<LIMIT>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(formatter, "a UTF-8 string of at most {LIMIT} bytes")
            }

            fn visit_str<E: Error>(self, text: &str) -> Result<Self::Value, E> {
                if text.len() > LIMIT {
                    return Err(E::invalid_length(text.len(), &self));
                }
                Ok(BoundedText(text.to_owned()))
            }
        }

        deserializer.deserialize_str(TextVisitor)
    }
}
