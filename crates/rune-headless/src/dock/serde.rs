//! Depth-bounded [`serde::Deserialize`] implementation for [`DockNode`].
//!
//! Preserves `serde`'s default externally tagged wire format for both map- and sequence-encoded
//! struct variants while rejecting inputs nested deeper than [`MAX_DOCK_DEPTH`].

use std::fmt;
use std::marker::PhantomData;

use serde::Deserialize;
use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};

use super::{DockAxis, DockNode, MAX_DOCK_DEPTH};

const VARIANTS: &[&str] = &["Leaf", "Split"];
const SPLIT_FIELDS: &[&str] = &["axis", "ratio", "first", "second"];

#[derive(Deserialize)]
#[serde(variant_identifier)]
enum NodeVariant {
    Leaf,
    Split,
}

#[derive(Deserialize)]
#[serde(field_identifier, rename_all = "lowercase")]
enum SplitField {
    Axis,
    Ratio,
    First,
    Second,
    #[serde(other)]
    Ignore,
}

struct DepthSeed<Id> {
    remaining: usize,
    marker: PhantomData<fn() -> Id>,
}

impl<'de, Id: Deserialize<'de>> DeserializeSeed<'de> for DepthSeed<Id> {
    type Value = DockNode<Id>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_enum(
            "DockNode",
            VARIANTS,
            NodeVisitor { remaining: self.remaining, marker: PhantomData },
        )
    }
}

struct NodeVisitor<Id> {
    remaining: usize,
    marker: PhantomData<fn() -> Id>,
}

impl<'de, Id: Deserialize<'de>> Visitor<'de> for NodeVisitor<Id> {
    type Value = DockNode<Id>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("enum DockNode")
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<Self::Value, A::Error> {
        match data.variant()? {
            (NodeVariant::Leaf, variant) => Ok(DockNode::Leaf(variant.newtype_variant()?)),
            (NodeVariant::Split, variant) => {
                let Some(next) = self.remaining.checked_sub(1) else {
                    return Err(de::Error::custom("dock layout exceeds maximum nesting depth"));
                };
                variant.struct_variant(
                    SPLIT_FIELDS,
                    SplitVisitor { remaining: next, marker: PhantomData },
                )
            }
        }
    }
}

struct SplitVisitor<Id> {
    remaining: usize,
    marker: PhantomData<fn() -> Id>,
}

impl<Id> SplitVisitor<Id> {
    #[inline]
    fn child_seed(&self) -> DepthSeed<Id> {
        DepthSeed { remaining: self.remaining, marker: PhantomData }
    }
}

impl<'de, Id: Deserialize<'de>> Visitor<'de> for SplitVisitor<Id> {
    type Value = DockNode<Id>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("struct variant DockNode::Split")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let axis = seq.next_element()?.ok_or_else(|| de::Error::invalid_length(0, &self))?;
        let ratio = seq.next_element()?.ok_or_else(|| de::Error::invalid_length(1, &self))?;
        let first = Box::new(
            seq.next_element_seed(self.child_seed())?
                .ok_or_else(|| de::Error::invalid_length(2, &self))?,
        );
        let second = Box::new(
            seq.next_element_seed(self.child_seed())?
                .ok_or_else(|| de::Error::invalid_length(3, &self))?,
        );
        Ok(DockNode::Split { axis, ratio, first, second })
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut axis: Option<DockAxis> = None;
        let mut ratio: Option<f32> = None;
        let mut first: Option<Box<DockNode<Id>>> = None;
        let mut second: Option<Box<DockNode<Id>>> = None;
        while let Some(field) = map.next_key::<SplitField>()? {
            match field {
                SplitField::Axis => {
                    if axis.is_some() { return Err(de::Error::duplicate_field("axis")); }
                    axis = Some(map.next_value()?);
                }
                SplitField::Ratio => {
                    if ratio.is_some() { return Err(de::Error::duplicate_field("ratio")); }
                    ratio = Some(map.next_value()?);
                }
                SplitField::First => {
                    if first.is_some() { return Err(de::Error::duplicate_field("first")); }
                    first = Some(Box::new(map.next_value_seed(self.child_seed())?));
                }
                SplitField::Second => {
                    if second.is_some() { return Err(de::Error::duplicate_field("second")); }
                    second = Some(Box::new(map.next_value_seed(self.child_seed())?));
                }
                SplitField::Ignore => {
                    let _: de::IgnoredAny = map.next_value()?;
                }
            }
        }
        let axis = axis.ok_or_else(|| de::Error::missing_field("axis"))?;
        let ratio = ratio.ok_or_else(|| de::Error::missing_field("ratio"))?;
        let first = first.ok_or_else(|| de::Error::missing_field("first"))?;
        let second = second.ok_or_else(|| de::Error::missing_field("second"))?;
        Ok(DockNode::Split { axis, ratio, first, second })
    }
}

impl<'de, Id: Deserialize<'de>> Deserialize<'de> for DockNode<Id> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        DepthSeed { remaining: MAX_DOCK_DEPTH, marker: PhantomData }.deserialize(deserializer)
    }
}
