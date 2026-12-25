//! Campos personalizados (docs/personalizacion.md): lectura de lo que escribe el usuario y
//! presentación de los valores. La API valida de nuevo cada valor.

use serde_json::Value;

use crate::model::{Card, CustomField};

/// Tipos de campo, en el orden en que se ofrecen.
pub const KINDS: [&str; 5] = ["text", "number", "date", "checkbox", "list"];
pub const MAX_TEXT: usize = 1000;
const MAX_NUMBER: f64 = 1e15;

/// Número escrito por el usuario con el separador decimal de su idioma (`,` o `.`); el otro
/// signo se toma como separador de miles. `None` si no es un número admitido.
pub fn parse_number(input: &str, decimal: char) -> Option<f64> {
    let group = if decimal == ',' { '.' } else { ',' };
    let normalized: String = input
        .trim()
        .chars()
        .filter(|c| *c != group && !c.is_whitespace() && *c != '\u{202f}')
        .map(|c| if c == decimal { '.' } else { c })
        .collect();
    let valid = !normalized.is_empty()
        && normalized.chars().enumerate().all(|(i, c)| c.is_ascii_digit() || c == '.' || (i == 0 && "+-".contains(c)))
        && normalized.matches('.').count() <= 1
        && normalized.chars().any(|c| c.is_ascii_digit());
    let value: f64 = if valid { normalized.parse().ok()? } else { return None };
    (value.is_finite() && value.abs() <= MAX_NUMBER).then_some(value)
}

/// Número con el separador decimal del idioma y sin decimales sobrantes (`2.50` → `2,5`).
pub fn format_number(value: f64, decimal: char) -> String {
    let text = if value.fract() == 0.0 && value.abs() < 1e15 {
        // Sin decimales: se escribe como entero (la conversión es exacta en este intervalo)
        format!("{value:.0}")
    } else {
        let text = format!("{value:.10}");
        text.trim_end_matches('0').trim_end_matches('.').to_owned()
    };
    if decimal == '.' { text } else { text.replace('.', &decimal.to_string()) }
}

/// Valor como número, venga como número JSON o como texto.
pub fn as_number(value: &Value) -> Option<f64> {
    value.as_f64().or_else(|| value.as_str()?.parse().ok())
}

/// Valor JSON de un número: entero si no tiene decimales (como lo escribiría la API).
pub fn number_value(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.0e15 {
        // Exacto: |value| < 2^53
        #[expect(clippy::cast_possible_truncation, reason = "comprobado que es entero y cabe")]
        let int = value as i64;
        Value::from(int)
    } else {
        Value::from(value)
    }
}

/// Texto de un valor; las fechas las formatea `format_date` (la interfaz conoce el idioma).
pub fn format_value(field: &CustomField, value: &Value, decimal: char, format_date: impl Fn(&str) -> String) -> String {
    match field.kind.as_str() {
        "number" => as_number(value).map(|n| format_number(n, decimal)).unwrap_or_default(),
        "date" => value.as_str().map(format_date).unwrap_or_default(),
        "checkbox" => field.name.clone(),
        "list" => value
            .as_str()
            .and_then(|id| field.options.iter().find(|o| o.id == id))
            .map(|o| o.name.clone())
            .unwrap_or_default(),
        _ => value.as_str().map(str::to_owned).unwrap_or_default(),
    }
}

/// Campos con valor que se ven en el frontal, en el orden del tablero.
pub fn front_fields<'a>(card: &'a Card, fields: &'a [CustomField]) -> Vec<(&'a CustomField, &'a Value)> {
    fields
        .iter()
        .filter(|f| f.show_on_front)
        .filter_map(|f| card.field_value(&f.id).filter(|v| !v.is_null()).map(|v| (f, v)))
        .collect()
}

/// Color de la opción elegida en un campo de tipo lista.
pub fn option_color<'a>(field: &'a CustomField, value: &Value) -> Option<&'a str> {
    let id = value.as_str()?;
    field.options.iter().find(|o| o.id == id)?.color.as_deref()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::model::FieldOption;

    fn field(kind: &str, show: bool) -> CustomField {
        CustomField {
            id: format!("f-{kind}"),
            board_id: "b1".into(),
            name: "Campo".into(),
            kind: kind.into(),
            options: vec![FieldOption { id: "o1".into(), name: "Alta".into(), color: Some("red".into()) }],
            show_on_front: show,
            sum_in_lists: false,
            unit: None,
            position: "a0".into(),
            version: 1,
        }
    }

    #[test]
    fn reads_numbers_as_each_language_writes_them() {
        assert_eq!(parse_number("1.234,5", ','), Some(1234.5));
        assert_eq!(parse_number("12,75", ','), Some(12.75));
        assert_eq!(parse_number("1,234.5", '.'), Some(1234.5));
        assert_eq!(parse_number(" -3 ", '.'), Some(-3.0));
        assert_eq!(parse_number("", ','), None);
        assert_eq!(parse_number("12abc", ','), None);
        assert_eq!(parse_number("1e20", '.'), None);
        assert_eq!(parse_number("2.000.000.000.000.000", ','), None);
    }

    #[test]
    fn formats_numbers_and_values() {
        assert_eq!(format_number(2.5, ','), "2,5");
        assert_eq!(format_number(3.0, ','), "3");
        assert_eq!(format_number(-0.125, '.'), "-0.125");
        assert_eq!(number_value(3.0), json!(3));
        assert_eq!(number_value(2.5), json!(2.5));
        let date = |iso: &str| iso[..10].to_owned();
        assert_eq!(format_value(&field("number", false), &json!(1234.5), ',', date), "1234,5");
        assert_eq!(format_value(&field("date", false), &json!("2026-12-20T09:00:00.000000Z"), ',', date), "2026-12-20");
        assert_eq!(format_value(&field("checkbox", false), &json!(true), ',', date), "Campo");
        assert_eq!(format_value(&field("list", false), &json!("o1"), ',', date), "Alta");
        assert_eq!(format_value(&field("list", false), &json!("borrada"), ',', date), "");
        assert_eq!(option_color(&field("list", false), &json!("o1")), Some("red"));
    }

    #[test]
    fn shows_on_the_front_only_marked_fields_with_a_value() {
        let fields = [field("text", true), field("number", false), field("list", true)];
        let card: Card = serde_json::from_value(json!({
            "id": "c1", "title": "T", "position": "a0",
            "custom_fields": [{ "field_id": "f-number", "value": 3 }, { "field_id": "f-list", "value": "o1" }],
        }))
        .unwrap();
        let front: Vec<&str> = front_fields(&card, &fields).into_iter().map(|(f, _)| f.id.as_str()).collect();
        assert_eq!(front, ["f-list"]);
    }
}
