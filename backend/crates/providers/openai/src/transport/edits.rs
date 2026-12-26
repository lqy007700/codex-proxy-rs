//! 记录出站兼容处理移除的字段，保留原值和插入位置以便恢复

use serde_json::{Map, Value};

#[derive(Default)]
pub(super) struct BodyEdits(Vec<RemovedField>);

struct RemovedField {
    parent: String,
    key: &'static str,
    index: usize,
    value: Value,
}

impl BodyEdits {
    pub(super) fn remove(
        &mut self,
        fields: &mut Map<String, Value>,
        key: &'static str,
        parent: impl FnOnce() -> String,
    ) {
        if fields.contains_key(key)
            && let Some(index) = fields.keys().position(|name| name == key)
            && let Some(value) = fields.shift_remove(key)
        {
            self.0.push(RemovedField {
                parent: parent(),
                key,
                index,
                value,
            });
        }
    }

    pub(super) fn restore(&mut self, body: &mut Value) {
        for edit in self.0.drain(..).rev() {
            if let Some(Value::Object(fields)) = body.pointer_mut(&edit.parent) {
                fields.shift_insert(edit.index, edit.key.into(), edit.value);
            }
        }
    }
}
