use crate::ai_host::FunctionCall;
use serde_json::{Value, json};

const MAX_BYTES: usize = 384 * 1024;
const TARGET_BYTES: usize = 192 * 1024;

struct ToolOutput {
    index: usize,
    note: String,
}

pub(crate) struct Conversation {
    items: Vec<Value>,
    bytes: usize,
    limit: usize,
    latest_round: usize,
    outputs: Vec<ToolOutput>,
}

impl Conversation {
    pub(crate) fn new(prompt: &str) -> Self {
        let mut history = Self {
            items: Vec::new(),
            bytes: 2, // Colchetes do array JSON.
            limit: MAX_BYTES,
            latest_round: 1,
            outputs: Vec::new(),
        };
        history.push(json!({"role": "user", "content": prompt}));
        history
    }

    pub(crate) fn items(&self) -> &[Value] {
        &self.items
    }

    fn push(&mut self, item: Value) {
        self.bytes += item.to_string().len() + usize::from(!self.items.is_empty());
        self.items.push(item);
    }

    pub(crate) fn start_round(&mut self, items: Vec<Value>) {
        self.latest_round = self.items.len();
        for item in items {
            self.push(item);
        }
    }

    pub(crate) fn push_output(&mut self, call: &FunctionCall, output: String) {
        let end = call.arguments.floor_char_boundary(200);
        let args = &call.arguments[..end];
        let suffix = if end < call.arguments.len() {
            "…"
        } else {
            ""
        };
        let caution = if call.name == "run_command" {
            " Confira antes se o comando altera algo."
        } else {
            ""
        };
        let note = format!(
            "[Resultado antigo omitido: {} {args}{suffix}, {} bytes. A chamada pode ser refeita se necessário.{caution}]",
            call.name,
            output.len()
        );
        let index = self.items.len();
        self.push(json!({
            "type": "function_call_output",
            "call_id": call.call_id,
            "output": output,
        }));
        self.outputs.push(ToolOutput { index, note });
    }

    pub(crate) fn compact(&mut self) {
        if self.bytes > self.limit {
            // A folga mantém o prefixo estável por vários turnos após cada redução.
            self.reduce(
                TARGET_BYTES.min(self.limit / 2),
                self.latest_round,
                self.latest_round,
            );
        }
    }

    pub(crate) fn shrink_after_overflow(&mut self) -> bool {
        let before = self.bytes;
        let target = before / 2;
        self.reduce(target, self.latest_round, self.latest_round);
        // Se o histórico antigo não bastar, preserve pelo menos a saída mais recente.
        if self.bytes > target {
            let keep = self.outputs.last().map_or(1, |output| output.index);
            self.reduce(target, keep, self.items.len());
        }
        if self.bytes < before {
            self.limit = self.limit.min(self.bytes);
            true
        } else {
            false
        }
    }

    fn reduce(&mut self, target: usize, output_end: usize, call_end: usize) {
        for entry in self
            .outputs
            .iter()
            .take_while(|entry| entry.index < output_end)
        {
            if self.bytes <= target {
                return;
            }
            let value = &mut self.items[entry.index]["output"];
            if value.as_str() == Some(entry.note.as_str()) {
                continue;
            }
            let note = Value::String(entry.note.clone());
            self.bytes -= replace_if_smaller(value, note);
        }
        for item in &mut self.items[1..call_end] {
            if self.bytes <= target {
                break;
            }
            if item["type"] == "function_call"
                && let Some(arguments) = item.get_mut("arguments")
            {
                self.bytes -= compact_arguments(arguments);
            }
        }
    }
}

fn compact_arguments(arguments: &mut Value) -> usize {
    let Some(raw) = arguments.as_str().filter(|raw| raw.len() > 512) else {
        return 0;
    };
    let replacement = match serde_json::from_str::<Value>(raw) {
        Ok(Value::Object(mut fields)) => {
            for value in fields.values_mut() {
                if value.to_string().len() > 256 {
                    *value = json!("[Argumento antigo omitido do histórico]");
                }
            }
            let compact = Value::Object(fields).to_string();
            if compact.len() <= 512 {
                compact
            } else {
                json!({"omitted": "Argumentos antigos omitidos do histórico"}).to_string()
            }
        }
        _ => json!({"omitted": "Argumentos antigos omitidos do histórico"}).to_string(),
    };
    replace_if_smaller(arguments, Value::String(replacement))
}

fn replace_if_smaller(value: &mut Value, replacement: Value) -> usize {
    let before = value.to_string().len();
    let after = replacement.to_string().len();
    if before > after {
        *value = replacement;
    }
    before.saturating_sub(after)
}
