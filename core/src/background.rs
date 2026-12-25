//! Fondos de tablero (docs/personalizacion.md#fondos-de-tablero): los 8 colores y 6 degradados
//! de la paleta, cualquier color `#rrggbb` o una imagen propia, que llega con su tono medio.
//!
//! Lo que no se reconoce (de una versión más nueva) se pinta con el azul de la paleta.

use crate::model::Background;

/// Paleta: clave, primer tono y, en los degradados, el segundo. Los mismos que
/// `data/resources/style.css`.
pub const PRESETS: [(&str, &str, Option<&str>); 14] = [
    ("blue", "#1f6fb2", None),
    ("teal", "#1b7f79", None),
    ("green", "#3a7d44", None),
    ("yellow", "#a87c12", None),
    ("orange", "#c8601e", None),
    ("red", "#b23a2b", None),
    ("purple", "#6a4c9c", None),
    ("slate", "#4a5568", None),
    ("gradient-dawn", "#f29a6e", Some("#c2411f")),
    ("gradient-ocean", "#1279d0", Some("#0b3d6b")),
    ("gradient-forest", "#3a7d44", Some("#1b4d3e")),
    ("gradient-dusk", "#6a4c9c", Some("#2d1b4e")),
    ("gradient-aurora", "#1b7f79", Some("#6a4c9c")),
    ("gradient-ember", "#d24a26", Some("#7a1f12")),
];

/// Cómo se pinta un fondo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look<'a> {
    /// Clave de la paleta (las desconocidas pasan a `blue`).
    Preset(&'a str),
    /// Color libre, `#rrggbb` en minúsculas.
    Color(&'a str),
    /// Imagen propia: su nombre (32 hexadecimales) y su tono medio, si es válido.
    Image { name: &'a str, color: Option<&'a str> },
}

/// `#rrggbb` (mayúsculas o minúsculas).
pub fn is_hex_color(value: &str) -> bool {
    value.len() == 7 && value.starts_with('#') && value[1..].bytes().all(|b| b.is_ascii_hexdigit())
}

/// Nombre de imagen que genera el servidor: 32 hexadecimales en minúsculas. Es lo único que se
/// acepta para formar rutas de la caché y de la API.
pub fn is_image_name(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Componentes de un `#rrggbb`.
pub fn parse_hex(value: &str) -> Option<(u8, u8, u8)> {
    if !is_hex_color(value) {
        return None;
    }
    let channel = |i: usize| u8::from_str_radix(&value[i..i + 2], 16).ok();
    Some((channel(1)?, channel(3)?, channel(5)?))
}

pub fn to_hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

impl Background {
    /// Fondo de color: de la paleta o libre (el servidor deduce si es un degradado).
    pub fn color(value: &str) -> Self {
        let value = if is_hex_color(value) { value.to_ascii_lowercase() } else { value.to_owned() };
        Background { kind: "color".to_owned(), value, color: None }
    }

    pub fn look(&self) -> Look<'_> {
        match self.kind.as_str() {
            "image" if is_image_name(&self.value) => {
                Look::Image { name: &self.value, color: self.color.as_deref().filter(|c| is_hex_color(c)) }
            }
            "color" | "gradient" if is_hex_color(&self.value) => Look::Color(&self.value),
            "color" | "gradient" if PRESETS.iter().any(|(key, ..)| *key == self.value) => Look::Preset(&self.value),
            _ => Look::Preset("blue"),
        }
    }

    /// Nombre de la imagen, si el fondo es una imagen válida.
    pub fn image_name(&self) -> Option<&str> {
        match self.look() {
            Look::Image { name, .. } => Some(name),
            _ => None,
        }
    }

    /// Tono que representa el fondo donde no cabe entero (iconos de tablero, contraste del
    /// texto): el color, el promedio de un degradado o el tono medio de la imagen.
    pub fn rgb(&self) -> (u8, u8, u8) {
        let blue = (0x1f, 0x6f, 0xb2);
        match self.look() {
            Look::Color(hex) => parse_hex(hex).unwrap_or(blue),
            Look::Image { color, .. } => color.and_then(parse_hex).unwrap_or(blue),
            Look::Preset(key) => {
                let Some((_, first, second)) = PRESETS.iter().find(|(k, ..)| *k == key) else { return blue };
                let first = parse_hex(first).unwrap_or(blue);
                match second.and_then(parse_hex) {
                    // Media de los dos extremos, en u16 para no desbordar
                    Some(second) => {
                        let mid = |a: u8, b: u8| u8::try_from((u16::from(a) + u16::from(b)) / 2).unwrap_or(a);
                        (mid(first.0, second.0), mid(first.1, second.1), mid(first.2, second.2))
                    }
                    None => first,
                }
            }
        }
    }

    /// Si sobre este fondo se lee mejor el texto claro que el oscuro (contraste de la WCAG).
    pub fn is_dark(&self) -> bool {
        let luminance = relative_luminance(self.rgb());
        // Contraste con el blanco (1.05 / (L + 0.05)) frente al del negro ((L + 0.05) / 0.05)
        1.05 / (luminance + 0.05) >= (luminance + 0.05) / 0.05
    }
}

/// Luminancia relativa de la WCAG 2.
pub fn relative_luminance((r, g, b): (u8, u8, u8)) -> f64 {
    let linear = |c: u8| {
        let c = f64::from(c) / 255.0;
        if c <= 0.039_28 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn background(json: serde_json::Value) -> Background {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn reads_every_kind_of_background() {
        let preset = background(serde_json::json!({"type": "gradient", "value": "gradient-dawn"}));
        assert_eq!(preset.look(), Look::Preset("gradient-dawn"));
        // Los clientes antiguos mandaban los degradados como «color»
        assert_eq!(background(serde_json::json!({"type": "color", "value": "teal"})).look(), Look::Preset("teal"));
        assert_eq!(background(serde_json::json!({"type": "color", "value": "#3a7bd5"})).look(), Look::Color("#3a7bd5"));

        let name = "0123456789abcdef0123456789abcdef";
        let image = background(serde_json::json!({"type": "image", "value": name, "color": "#3c3e40"}));
        assert_eq!(image.look(), Look::Image { name, color: Some("#3c3e40") });
        assert_eq!(image.image_name(), Some(name));
        assert_eq!(image.rgb(), (0x3c, 0x3e, 0x40));
        // Sin color (o con uno que no vale), la imagen se tiñe del azul mientras tanto
        let bare = background(serde_json::json!({"type": "image", "value": name, "color": "red"}));
        assert_eq!(bare.look(), Look::Image { name, color: None });
    }

    #[test]
    fn unknown_or_unsafe_backgrounds_fall_back_to_blue() {
        for json in [
            serde_json::json!({"type": "color", "value": "magenta"}),
            serde_json::json!({"type": "pattern", "value": "stripes"}),
            serde_json::json!({"type": "color", "value": "#3a7bd"}),
            serde_json::json!({"type": "color", "value": "red; background: url(x)"}),
            // Un nombre de imagen que podría salir de la caché o cambiar la ruta de la API
            serde_json::json!({"type": "image", "value": "../../etc/passwd", "color": "#ffffff"}),
            serde_json::json!({"type": "image", "value": "0123456789ABCDEF0123456789ABCDEF"}),
        ] {
            let background = background(json);
            assert_eq!(background.look(), Look::Preset("blue"), "{background:?}");
            assert_eq!(background.image_name(), None);
        }
    }

    #[test]
    fn decides_the_text_color_by_contrast() {
        assert!(Background::color("blue").is_dark());
        assert!(Background::color("#000000").is_dark());
        assert!(!Background::color("#ffffff").is_dark());
        assert!(!Background::color("#f6d32d").is_dark(), "amarillo claro: texto oscuro");
        assert!(Background::color("gradient-dusk").is_dark());
        assert_eq!(Background::color("gradient-dawn").rgb(), (0xda, 0x6d, 0x46));
    }

    #[test]
    fn colors_are_sent_in_lower_case_and_without_the_image_tone() {
        let custom = Background::color("#3A7BD5");
        assert_eq!(custom.value, "#3a7bd5");
        assert_eq!(serde_json::to_value(&custom).unwrap(), serde_json::json!({"type": "color", "value": "#3a7bd5"}));
        assert_eq!(Background::color("gradient-ember").value, "gradient-ember");
        assert_eq!(to_hex((0x1f, 0x6f, 0xb2)), "#1f6fb2");
    }
}
