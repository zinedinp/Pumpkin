use crate::pumpkin::plugin::mod_config::{Host, Value};
use pumpkin_mod::config::Value as ConfigValue;
use pumpkin_wasm_host_common::state::PluginHostState;

impl Host for PluginHostState {
    fn get(&mut self, id: String) -> wasmtime::Result<Option<Value>> {
        let Some(mod_id) = &self.mod_id else {
            return Ok(None);
        };
        Ok(pumpkin_mod::live::value(mod_id, &id).and_then(to_wit))
    }
}

/// A config value as WIT has it; lists hold one type.
fn to_wit(value: ConfigValue) -> Option<Value> {
    Some(match value {
        ConfigValue::Bool(b) => Value::Boolean(b),
        ConfigValue::Int(i) => Value::Integer(i),
        ConfigValue::Float(f) => Value::Float(f),
        ConfigValue::Text(s) => Value::Text(s),
        ConfigValue::List(items) => match items.first() {
            Some(ConfigValue::Int(_)) => Value::Integers(
                items
                    .into_iter()
                    .map(|v| match v {
                        ConfigValue::Int(i) => Some(i),
                        _ => None,
                    })
                    .collect::<Option<_>>()?,
            ),
            Some(ConfigValue::Float(_)) => Value::Floats(
                items
                    .into_iter()
                    .map(|v| match v {
                        ConfigValue::Float(f) => Some(f),
                        _ => None,
                    })
                    .collect::<Option<_>>()?,
            ),
            _ => Value::Texts(
                items
                    .into_iter()
                    .map(|v| match v {
                        ConfigValue::Text(s) => Some(s),
                        _ => None,
                    })
                    .collect::<Option<_>>()?,
            ),
        },
    })
}
