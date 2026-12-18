//! `Serialize` for relation fields, joined models and morph columns, with the `serde` feature
//! (decision 0020).
//!
//! A model's relation fields flatten into its map: `#[model]` marks each one
//! `#[serde(flatten, serialize_with = "..")]`, and the function it names writes the loaded value
//! under the field's name and each aggregate under a key that starts with it, such as
//! `posts_count` or `posts_sum_votes`.

use std::borrow::Cow;
use std::rc::Rc;

use serde::ser::{SerializeMap, SerializeStruct};
use serde::{Serialize, Serializer};

use super::morph::{Morph, MorphKey, MorphTo, MorphType};
use super::relation::{AggregateValue, Joined};

erased_serde::serialize_trait_object!(AggregateValue);

/// A serde `rename_all` rule, as it renames a snake_case field. A relation's keys follow the
/// model's rule. Not public API.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum SerdeRename {
    None,
    Upper,
    Pascal,
    Camel,
    Kebab,
    ScreamingKebab,
}

impl SerdeRename {
    /// Renames `key`, a snake_case name, with the rule.
    fn apply(self, key: &str) -> Cow<'_, str> {
        match self {
            Self::None => Cow::Borrowed(key),
            Self::Upper => Cow::Owned(key.to_ascii_uppercase()),
            Self::Pascal | Self::Camel => {
                let mut renamed = String::with_capacity(key.len());
                let mut capitalize = matches!(self, Self::Pascal);
                for character in key.chars() {
                    if character == '_' {
                        capitalize = true;
                    } else if capitalize {
                        renamed.push(character.to_ascii_uppercase());
                        capitalize = false;
                    } else {
                        renamed.push(character);
                    }
                }
                Cow::Owned(renamed)
            }
            Self::Kebab => Cow::Owned(key.replace('_', "-")),
            Self::ScreamingKebab => Cow::Owned(key.to_ascii_uppercase().replace('_', "-")),
        }
    }
}

/// The keys of a relation field's entries in its model's map: the field's name, renamed with the
/// model's `rename_all` rule, and the aggregates' keys, which start with it. Not public API.
#[doc(hidden)]
#[derive(Debug)]
pub struct RelationKeys {
    pub field: &'static str,
    pub rename: SerdeRename,
}

impl RelationKeys {
    fn key(&self, suffix: &str) -> String {
        if suffix.is_empty() {
            self.rename.apply(self.field).into_owned()
        } else {
            self.rename.apply(&format!("{}{suffix}", self.field)).into_owned()
        }
    }
}

/// The suffix of an aggregate's key: `_count`, `_exists`, or `_sum_votes` for `sum(posts.votes)`.
fn suffix(aggregate: &str) -> String {
    match aggregate.split_once('(') {
        Some((function, column)) => {
            let column = column.trim_end_matches(')');
            let column = column.rsplit_once('.').map_or(column, |(_, column)| column);
            format!("_{function}_{column}")
        }
        None => format!("_{aggregate}"),
    }
}

/// A relation field, which writes its entries into its model's map. Not public API.
#[doc(hidden)]
#[diagnostic::on_unimplemented(
    message = "the relation `{Self}` can't serialize",
    label = "its related model or join row doesn't implement `Serialize`",
    note = "derive `Serialize` on the join row, or mark the field `#[serde(skip)]`"
)]
pub trait SerializeRelation {
    fn __serialize<S: Serializer>(&self, keys: &RelationKeys, serializer: S) -> Result<S::Ok, S::Error>;
}

/// The related model, untagged, if the relation is loaded.
impl<T: Serialize> SerializeRelation for MorphTo<T> {
    fn __serialize<S: Serializer>(&self, keys: &RelationKeys, serializer: S) -> Result<S::Ok, S::Error> {
        entries(serializer, keys, self.try_loaded(), &[])
    }
}

/// Writes a relation field's entries: its loaded value under the field's name, if it's loaded, and
/// each aggregate queried for it.
pub(crate) fn entries<S: Serializer, V: Serialize + ?Sized>(
    serializer: S,
    keys: &RelationKeys,
    value: Option<&V>,
    aggregates: &[(Rc<str>, Rc<dyn AggregateValue>)],
) -> Result<S::Ok, S::Error> {
    let mut map = serializer.serialize_map(None)?;
    if let Some(value) = value {
        map.serialize_entry(&keys.key(""), value)?;
    }
    for (key, value) in aggregates {
        map.serialize_entry(&keys.key(&suffix(key)), &**value)?;
    }
    map.end()
}

/// A model with its join row: the model's entries, and the join row under `join`.
impl<N: Serialize, J: Serialize> Serialize for Joined<N, J> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        #[serde(crate = "serde")]
        struct Entries<'a, N, J> {
            #[serde(flatten)]
            model: &'a N,
            join: &'a J,
        }

        Entries {
            model: &**self,
            join: &self.join,
        }
        .serialize(serializer)
    }
}

/// The morph name, such as `"post"`.
impl<E: Morph> Serialize for MorphType<E> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.name())
    }
}

/// `{ "type": "post", "id": 1 }`.
impl<E: Morph> Serialize for MorphKey<E>
where
    E::Key: Serialize,
{
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut key = serializer.serialize_struct("MorphKey", 2)?;
        key.serialize_field("type", &self.morph_type)?;
        key.serialize_field("id", &self.id)?;
        key.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_keys_start_with_the_field_and_follow_the_rule() {
        let keys = |rename| RelationKeys {
            field: "blog_posts",
            rename,
        };
        assert_eq!(keys(SerdeRename::None).key(&suffix("count")), "blog_posts_count");
        assert_eq!(
            keys(SerdeRename::None).key(&suffix("sum(posts.up_votes)")),
            "blog_posts_sum_up_votes"
        );
        assert_eq!(keys(SerdeRename::Camel).key(&suffix("exists")), "blogPostsExists");
        assert_eq!(keys(SerdeRename::Pascal).key(""), "BlogPosts");
        assert_eq!(
            keys(SerdeRename::Upper).key(&suffix("max(posts.at)")),
            "BLOG_POSTS_MAX_AT"
        );
        assert_eq!(keys(SerdeRename::Kebab).key(&suffix("count")), "blog-posts-count");
        assert_eq!(keys(SerdeRename::ScreamingKebab).key(""), "BLOG-POSTS");
    }
}
