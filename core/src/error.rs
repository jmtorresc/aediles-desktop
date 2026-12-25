//! Errores del núcleo.

use std::fmt;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Sin conexión con el servidor (red caída, DNS, tiempo agotado).
    #[error("network error: {0}")]
    Network(String),
    /// El certificado del servidor no se puede verificar (caducado, de otro nombre, sin la
    /// cadena completa…). Como la red, se reintenta: suele arreglarse en el servidor.
    #[error("the server certificate could not be verified: {0}")]
    Certificate(String),
    /// La API respondió con un error.
    #[error("{0}")]
    Api(ApiError),
    /// La sesión ha caducado o se ha revocado: hay que volver a iniciar sesión.
    #[error("the session has expired")]
    Unauthorized,
    /// El inicio de sesión no se completó (cancelado, `state` distinto, error del servidor).
    #[error("sign-in failed: {0}")]
    Auth(String),
    #[error("database error: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("invalid data: {0}")]
    Data(String),
}

/// Error de la API con el mensaje (ya traducido por el servidor) y los errores de validación.
#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub message: String,
    pub errors: Vec<(String, String)>,
    /// Código del error cuando la API lo da (`terms_required`…), para distinguirlo sin leer el mensaje.
    pub code: Option<String>,
    /// Segundos de espera que pide el servidor (`Retry-After` de un 429).
    pub retry_after: Option<u64>,
}

impl fmt::Display for ApiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.errors.first() {
            Some((_, first)) => f.write_str(first),
            None => f.write_str(&self.message),
        }
    }
}

impl Error {
    /// Fallo transitorio que justifica reintentar más tarde (red, 5xx, 429).
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Network(_) | Error::Certificate(_) => true,
            Error::Api(e) => e.status >= 500 || e.status == 429 || e.status == 408,
            _ => false,
        }
    }

    /// El servidor (o un proxy por delante, como un nginx con `client_max_body_size` bajo)
    /// rechaza la subida por su tamaño.
    pub fn is_too_large(&self) -> bool {
        matches!(self, Error::Api(e) if e.status == 413)
    }

    /// La API rechaza la escritura porque la cuenta no ha aceptado los términos de uso vigentes
    /// (`403` con `code: "terms_required"`): no se pierde nada, se reintenta al aceptarlos.
    pub fn is_terms_required(&self) -> bool {
        matches!(self, Error::Api(e) if e.status == 403 && e.code.as_deref() == Some("terms_required"))
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Api(e) => Some(e.status),
            Error::Unauthorized => Some(401),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(error: reqwest::Error) -> Self {
        if error.is_decode() {
            Error::Data(error.to_string())
        } else if let Some(reason) = certificate_problem(&error) {
            Error::Certificate(reason)
        } else {
            Error::Network(error.to_string())
        }
    }
}

/// Códigos de Windows (`winerror.h`) al rechazar un certificado: emisor sin confianza
/// (`SEC_E_UNTRUSTED_ROOT`, `CERT_E_UNTRUSTEDROOT`, `CERT_E_CHAINING`), caducado
/// (`SEC_E_CERT_EXPIRED`, `CERT_E_EXPIRED`), de otro nombre (`SEC_E_WRONG_PRINCIPAL`,
/// `CERT_E_CN_NO_MATCH`), revocado (`CRYPT_E_REVOKED`) o que no vale (`SEC_E_CERT_UNKNOWN`).
const WINDOWS_CERTIFICATE_ERRORS: [i32; 9] = [
    0x8009_0325_u32.cast_signed(),
    0x800B_0109_u32.cast_signed(),
    0x800B_010A_u32.cast_signed(),
    0x8009_0328_u32.cast_signed(),
    0x800B_0101_u32.cast_signed(),
    0x8009_0322_u32.cast_signed(),
    0x800B_010F_u32.cast_signed(),
    0x8009_2010_u32.cast_signed(),
    0x8009_0327_u32.cast_signed(),
];

/// Si el error viene de verificar el certificado del servidor, su motivo. reqwest no lo dice
/// por sí mismo: se busca en la cadena de causas el mensaje de OpenSSL (`native-tls`, que añade
/// entre paréntesis el motivo, como «unable to get local issuer certificate»), el de rustls o el
/// código de Windows, que da el mensaje en el idioma del sistema.
fn certificate_problem(error: &(dyn std::error::Error + 'static)) -> Option<String> {
    let mut source = Some(error);
    while let Some(current) = source {
        let message = current.to_string();
        if message.contains("certificate verify failed")
            || message.contains("invalid peer certificate")
            || WINDOWS_CERTIFICATE_ERRORS.iter().any(|code| message.ends_with(&format!("(os error {code})")))
        {
            return Some(message);
        }
        source = current.source();
    }
    None
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Error::Data(error.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Error con causa, como los que envuelven reqwest e hyper.
    #[derive(Debug)]
    struct Wrapped(&'static str, Option<Box<Wrapped>>);

    impl fmt::Display for Wrapped {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(self.0)
        }
    }

    impl std::error::Error for Wrapped {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.1.as_deref().map(|e| e as _)
        }
    }

    #[test]
    fn recognizes_uploads_rejected_for_their_size() {
        let api = |status| {
            Error::Api(ApiError {
                status,
                message: "Payload Too Large".into(),
                errors: vec![],
                code: None,
                retry_after: None,
            })
        };
        assert!(api(413).is_too_large());
        assert!(!api(422).is_too_large());
        assert!(!Error::Network("x".into()).is_too_large());
    }

    #[test]
    fn recognizes_writes_refused_until_the_terms_are_accepted() {
        let api = |status, code: Option<&str>| {
            Error::Api(ApiError {
                status,
                message: "Forbidden".into(),
                errors: vec![],
                code: code.map(str::to_owned),
                retry_after: None,
            })
        };
        assert!(api(403, Some("terms_required")).is_terms_required());
        // Ni se reintenta como un fallo de red ni es un 403 cualquiera (sin permiso)
        assert!(!api(403, Some("terms_required")).is_transient());
        assert!(!api(403, None).is_terms_required());
        assert!(!api(422, Some("terms_required")).is_terms_required());
        assert!(!Error::Unauthorized.is_terms_required());
    }

    #[test]
    fn finds_the_certificate_problem_among_the_causes() {
        let openssl = "error:0A000086:SSL routines:tls_post_process_server_certificate:certificate verify failed:\
                       ../ssl/statem/statem_clnt.c:2125: (unable to get local issuer certificate)";
        let chain = Wrapped(
            "error sending request",
            Some(Box::new(Wrapped("client error (Connect)", Some(Box::new(Wrapped(openssl, None)))))),
        );
        assert_eq!(certificate_problem(&chain).as_deref(), Some(openssl));
        // Windows da el mensaje en el idioma del sistema: se reconoce por su código
        let windows = "La cadena de certificación la emitió una entidad en la que no se confía. (os error -2146893019)";
        assert_eq!(
            certificate_problem(&Wrapped("connect", Some(Box::new(Wrapped(windows, None))))).as_deref(),
            Some(windows)
        );
        let refused =
            Wrapped("error sending request", Some(Box::new(Wrapped("Connection refused (os error 111)", None))));
        assert_eq!(certificate_problem(&refused), None);
        assert!(Error::Certificate(openssl.to_owned()).is_transient());
    }
}
