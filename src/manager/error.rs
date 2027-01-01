use std::io;

/// Error tipado de las operaciones del gestor.
///
/// Reemplaza al antiguo `Box<dyn Error>` para conservar la fuente original y
/// para que la interfaz pueda distinguir fallos que probablemente requieren
/// intervención del usuario (corregir configuración, liberar un puerto,
/// reparar datos) de errores de sistema potencialmente transitorios.
#[derive(Debug)]
pub enum ManagerError {
    /// Entrada inválida o precondición incumplida: el usuario debe corregir
    /// la configuración o el estado antes de reintentar.
    Invalid(String),
    /// Fallo de E/S del sistema: archivos, procesos, sockets o registro.
    Io(io::Error),
    /// Datos persistidos o JSON malformado.
    Json(serde_json::Error),
    /// Operación que no pudo completarse; el mensaje indica qué revisar.
    Failure(String),
}

impl ManagerError {
    /// True cuando la causa no se resuelve reintentando sin cambios: el usuario
    /// (o el estado del equipo) debe intervenir. Los errores de E/S transitorios
    /// —timeouts, conexiones rechazadas o reinicios— devuelven false.
    pub fn requires_intervention(&self) -> bool {
        match self {
            Self::Invalid(_) | Self::Json(_) | Self::Failure(_) => true,
            Self::Io(error) => !matches!(
                error.kind(),
                io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::Interrupted
                    | io::ErrorKind::WouldBlock
            ),
        }
    }

    /// Clasificación estable para telemetría o depuración.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Invalid(_) => "invalid",
            Self::Io(_) => "io",
            Self::Json(_) => "json",
            Self::Failure(_) => "failure",
        }
    }
}

impl std::fmt::Display for ManagerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) | Self::Failure(message) => f.write_str(message),
            Self::Io(error) => write!(f, "{error}"),
            Self::Json(error) => write!(f, "Datos inválidos o corruptos: {error}"),
        }
    }
}

impl std::error::Error for ManagerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Json(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for ManagerError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for ManagerError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

impl From<std::time::SystemTimeError> for ManagerError {
    fn from(error: std::time::SystemTimeError) -> Self {
        Self::Failure(format!("El reloj del sistema no es válido: {error}"))
    }
}

impl From<std::string::FromUtf8Error> for ManagerError {
    fn from(error: std::string::FromUtf8Error) -> Self {
        Self::Failure(format!("Respuesta inválida: {error}"))
    }
}
