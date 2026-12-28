//! JSON gravado no banco com os mesmos separadores do `json.dumps` do Python,
//! para que as duas versões produzam linhas idênticas.

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::ser::Formatter;
use std::io::{self, Write};

struct PythonFormatter;

impl Formatter for PythonFormatter {
    fn begin_array_value<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_key<W: ?Sized + Write>(&mut self, w: &mut W, first: bool) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_value<W: ?Sized + Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
}

/// Texto de um conjunto pequeno e fixo, que no código é constante.
pub type Name = &'static str;

/// Lê um `Name` de volta. A memória fica reservada até o processo acabar; são poucos nomes,
/// lidos uma vez por tarefa retomada.
pub fn name<'de, D: Deserializer<'de>>(source: D) -> Result<Name, D::Error> {
    Ok(String::deserialize(source)?.leak())
}

pub fn optional_name<'de, D: Deserializer<'de>>(source: D) -> Result<Option<Name>, D::Error> {
    Ok(Option::<String>::deserialize(source)?.map(|s| &*s.leak()))
}

pub fn dumps<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<String> {
    let mut out = Vec::new();
    value.serialize(&mut serde_json::Serializer::with_formatter(
        &mut out,
        PythonFormatter,
    ))?;
    Ok(String::from_utf8(out).expect("serde_json só produz UTF-8"))
}
