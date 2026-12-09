//! The look answer's conversion. Modules themselves are tested with the mod host
//! (`pumpkin-wasm-host`), which loads them.

use super::bindings::look_provider::exports::mod_server::look::provider::Answer;
use super::bindings::look_provider::mod_server::look::elements::{Element, Item};
use super::look::gathered;

#[test]
fn answers_convert_to_the_protocol() {
    let answer = Answer {
        order: 500,
        lines: vec![vec![
            Element::Text(r#"{"translate":"k"}"#.into()),
            Element::Item(Item {
                id: "minecraft:coal".into(),
                count: 7,
            }),
            Element::Space(4),
        ]],
    };
    let gathered = gathered(answer);
    assert_eq!(gathered.order, 500);
    assert_eq!(
        gathered.lines,
        vec![vec![
            pumpkin_protocol::java::melon_look::Element::Text(r#"{"translate":"k"}"#.into()),
            pumpkin_protocol::java::melon_look::Element::Item(
                pumpkin_protocol::java::melon_look::ItemRef {
                    id: "minecraft:coal".into(),
                    count: 7,
                }
            ),
            pumpkin_protocol::java::melon_look::Element::Space(4),
        ]]
    );
}
