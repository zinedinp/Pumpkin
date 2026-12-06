//! `melon:look`: the look panel's server lines, between Melon clients and
//! a server whose mods add them. JSON bodies:
//!
//! - `{"hello":2}` (client → server, once): the client speaks version 2;
//!   the server answers with its own `{"hello":2}`.
//! - `{"block":[x,y,z]}` or `{"entity":id}` (client → server): what the
//!   player looks at.
//! - An answer (server → client): the target, `source`, `order` and
//!   `lines`, one per source.

// TODO(upstream): Melon-specific, like `melon_movement`.

use serde_json::{Map, Value, json};

/// The plugin channel.
pub const CHANNEL: &str = "melon:look";
/// The protocol version this server speaks.
pub const VERSION: u32 = 2;
/// Most lines one source may send; Melon drops the rest.
pub const MAX_LINES: usize = 16;

/// What a player looks at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// A block, by position.
    Block([i32; 3]),
    /// An entity, by network id.
    Entity(i32),
}

/// A client message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    /// `{"hello":n}`: the client speaks version `n`.
    Hello(u32),
    /// What the player looks at.
    Look(Target),
}

/// Parses a client message; none when it is malformed or `{}`.
#[must_use]
pub fn parse_request(data: &[u8]) -> Option<Request> {
    let value: Value = serde_json::from_slice(data).ok()?;
    let object = value.as_object()?;
    if let Some(hello) = object.get("hello") {
        return Some(Request::Hello(u32::try_from(hello.as_u64()?).ok()?));
    }
    if let Some(block) = object.get("block") {
        let [x, y, z] = block.as_array()?.as_slice() else {
            return None;
        };
        let coord = |value: &Value| i32::try_from(value.as_i64()?).ok();
        return Some(Request::Look(Target::Block([
            coord(x)?,
            coord(y)?,
            coord(z)?,
        ])));
    }
    let entity = i32::try_from(object.get("entity")?.as_i64()?).ok()?;
    Some(Request::Look(Target::Entity(entity)))
}

/// The server's `{"hello":2}`.
#[must_use]
pub fn hello() -> Vec<u8> {
    json!({ "hello": VERSION }).to_string().into_bytes()
}

/// An item and how many.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemRef {
    pub id: String,
    pub count: u32,
}

/// A line element, as Melon draws it.
#[derive(Clone, Debug, PartialEq)]
pub enum Element {
    /// A text component as JSON text; a plain JSON string is literal text.
    Text(String),
    Item(ItemRef),
    Items {
        items: Vec<ItemRef>,
        columns: u32,
    },
    /// A bar filled from 0 to 1; `text` is component JSON, `color` `#rrggbb`.
    Progress {
        value: f32,
        text: Option<String>,
        color: Option<String>,
    },
    Hearts {
        value: f32,
        max: f32,
    },
    /// Empty width in GUI pixels.
    Space(u32),
}

/// Elements left to right.
pub type Line = Vec<Element>;

/// One source's lines for a target.
#[derive(Clone, Debug, PartialEq)]
pub struct Answer {
    pub target: Target,
    /// The mod id the lines come from; a newer answer replaces its lines.
    pub source: String,
    /// Lines sort by it, lowest first.
    pub order: i32,
    pub lines: Vec<Line>,
}

impl Answer {
    /// The JSON body, with at most [`MAX_LINES`] lines.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut body = Map::new();
        match self.target {
            Target::Block(pos) => body.insert("block".into(), json!(pos)),
            Target::Entity(id) => body.insert("entity".into(), json!(id)),
        };
        body.insert("source".into(), json!(self.source));
        body.insert("order".into(), json!(self.order));
        let lines: Vec<Value> = self
            .lines
            .iter()
            .take(MAX_LINES)
            .map(|line| Value::Array(line.iter().map(Element::to_json).collect()))
            .collect();
        body.insert("lines".into(), Value::Array(lines));
        Value::Object(body).to_string().into_bytes()
    }
}

impl Element {
    fn to_json(&self) -> Value {
        match self {
            Self::Text(text) => json!({ "text": component(text) }),
            Self::Item(item) => item_json(item),
            Self::Items { items, columns } => json!({
                "items": items.iter().map(item_json).collect::<Vec<_>>(),
                "columns": columns,
            }),
            Self::Progress { value, text, color } => {
                let mut object = Map::new();
                object.insert("progress".into(), json!(value));
                if let Some(text) = text {
                    object.insert("text".into(), component(text));
                }
                if let Some(color) = color {
                    object.insert("color".into(), json!(color));
                }
                Value::Object(object)
            }
            Self::Hearts { value, max } => json!({ "hearts": value, "max": max }),
            Self::Space(width) => json!({ "space": width }),
        }
    }
}

fn item_json(item: &ItemRef) -> Value {
    json!({ "item": item.id, "count": item.count })
}

/// Component JSON text as a value; text that is no JSON stays literal.
fn component(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|_| Value::String(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hello_and_targets() {
        assert_eq!(parse_request(br#"{"hello":2}"#), Some(Request::Hello(2)));
        assert_eq!(
            parse_request(br#"{"block":[10,64,-3]}"#),
            Some(Request::Look(Target::Block([10, 64, -3])))
        );
        assert_eq!(
            parse_request(br#"{"entity":42}"#),
            Some(Request::Look(Target::Entity(42)))
        );
    }

    #[test]
    fn rejects_malformed_requests() {
        for body in [
            &b"not json"[..],
            b"[]",
            b"{}",
            br#"{"hello":-1}"#,
            br#"{"block":[1,2]}"#,
            br#"{"block":[1,2,1e3]}"#,
            br#"{"block":[1,2,9999999999]}"#,
            br#"{"entity":"7"}"#,
        ] {
            assert_eq!(
                parse_request(body),
                None,
                "{}",
                String::from_utf8_lossy(body)
            );
        }
    }

    #[test]
    fn hello_names_the_version() {
        assert_eq!(hello(), br#"{"hello":2}"#);
    }

    #[test]
    fn encodes_every_element() {
        let item = |id: &str, count| ItemRef {
            id: id.into(),
            count,
        };
        let answer = Answer {
            target: Target::Block([10, 64, -3]),
            source: "glance".into(),
            order: 500,
            lines: vec![
                vec![
                    Element::Text(r#"{"translate":"look.glance.fuel"}"#.into()),
                    Element::Text("not json".into()),
                    Element::Item(item("minecraft:coal", 7)),
                ],
                vec![Element::Items {
                    items: vec![item("minecraft:dirt", 66)],
                    columns: 9,
                }],
                vec![
                    Element::Progress {
                        value: 0.25,
                        text: Some(r#""smelting""#.into()),
                        color: Some("#ff8800".into()),
                    },
                    Element::Progress {
                        value: 1.0,
                        text: None,
                        color: None,
                    },
                ],
                vec![
                    Element::Hearts {
                        value: 14.0,
                        max: 20.0,
                    },
                    Element::Space(4),
                ],
            ],
        };
        let body: Value = serde_json::from_slice(&answer.encode()).unwrap();
        assert_eq!(
            body,
            json!({
                "block": [10, 64, -3],
                "source": "glance",
                "order": 500,
                "lines": [
                    [
                        { "text": { "translate": "look.glance.fuel" } },
                        { "text": "not json" },
                        { "item": "minecraft:coal", "count": 7 }
                    ],
                    [{ "items": [{ "item": "minecraft:dirt", "count": 66 }], "columns": 9 }],
                    [
                        { "progress": 0.25, "text": "smelting", "color": "#ff8800" },
                        { "progress": 1.0 }
                    ],
                    [{ "hearts": 14.0, "max": 20.0 }, { "space": 4 }]
                ]
            })
        );
    }

    #[test]
    fn entity_answers_cap_the_lines() {
        let answer = Answer {
            target: Target::Entity(7),
            source: "m".into(),
            order: -1,
            lines: vec![vec![Element::Space(1)]; MAX_LINES + 4],
        };
        let body: Value = serde_json::from_slice(&answer.encode()).unwrap();
        assert_eq!(body["entity"], json!(7));
        assert_eq!(body["order"], json!(-1));
        assert_eq!(body["lines"].as_array().map(Vec::len), Some(MAX_LINES));
    }
}
