use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use thiserror::Error;

/// Unified error type for `poe2-app` portable runtime and local HTTP API.
#[derive(Debug, Error)]
pub enum AppError {
    #[error("already running in this portable directory ({0})")]
    AlreadyRunning(String),
    #[error("{0}")]
    Conflict(String),
    #[error("{0}")]
    ServiceUnavailable(String),
    #[error("invalid input: {0}")]
    BadRequest(String),
    #[error("{0}")]
    Unreachable(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("data store error: {0}")]
    Data(#[from] poe2_data::DataError),
    #[error("{}", format_solver_error(.0))]
    Solver(#[from] poe2_solver::SolverError),
    #[error("market error: {0}")]
    Market(#[from] poe2_market::MarketError),
    #[error("vision error: {0}")]
    Vision(#[from] poe2_vision::VisionError),
    #[error("clipboard parse error: {0}")]
    Clipboard(#[from] poe2_core::ClipboardParseError),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("internal error: {0}")]
    Internal(String),
}

#[derive(Serialize)]
struct ErrorBody {
    error: String,
}

fn format_solver_error(err: &poe2_solver::SolverError) -> String {
    match err {
        poe2_solver::SolverError::GoalUnreachable => "Не удалось найти путь крафта до цели при текущих ограничениях (цель недостижима на выбранной базе при текущих правилах и доступных инструментах).".to_owned(),
        poe2_solver::SolverError::SearchLimitReached => "Лимит состояний графа исчерпан — цель не найдена в пределах лимита, увеличьте лимит поиска («Глубина LAO*»).".to_owned(),
        poe2_solver::SolverError::InvalidInput(msg) => {
            let reason = match *msg {
                "craft pool has no mod families" => "в каталоге жезлов нет доступных семейств модов",
                "pool base_id is disallowed by goal.allowed_bases" => "выбранная база жезла не допускается условиями цели",
                "max_states must be at least 4" => "лимит состояний графа должен быть не меньше 4",
                "budget must be finite and non-negative" => "бюджет должен быть конечным неотрицательным числом",
                "trade_time_penalty must be finite and non-negative" => "штраф за время торговли должен быть конечным неотрицательным числом",
                "sensitivity_pct must be in [0.0, 1.0)" => "параметр чувствительности весов должен быть в диапазоне [0%, 100%)",
                "must provide current_item or at least one entry_base" => "нужен текущий предмет или хотя бы одна стартовая база",
                "mod tier weight must be finite and non-negative" => "вес тира мода должен быть конечным неотрицательным числом",
                "desecration weight must be finite and non-negative" => "вес осквернения должен быть конечным неотрицательным числом",
                "entry base price must be finite and non-negative" => "цена стартовой базы должна быть конечным неотрицательным числом",
                "entry base affix mod_group not found in craft pool" => "мод стартовой базы отсутствует в пуле решателя",
                "current_item has more than 3 prefixes or suffixes" | "entry base exceeds 3 prefixes or 3 suffixes" => "на предмете указано больше 3 префиксов или 3 суффиксов",
                _ => "проверьте выбранные моды, тиры, ilvl и бюджет",
            };
            format!("Некорректные параметры расчёта крафта: {reason}.")
        }
        poe2_solver::SolverError::InvalidGraph(_) => {
            "Внутренняя ошибка построения графа крафта. Попробуйте изменить параметры цели и повторить расчёт.".to_owned()
        }
        poe2_solver::SolverError::ScratchTooSmall => {
            "Внутренняя ошибка буфера решателя. Перезапустите расчёт.".to_owned()
        }
        poe2_solver::SolverError::UnboundedSalvageCycle => {
            "Обнаружен некорректный цикл перезапуска с отрицательной стоимостью — проверьте цены валюты и стартовых баз.".to_owned()
        }
        poe2_solver::SolverError::ImproperPolicy => {
            "Не удалось построить устойчивую стратегию крафта, гарантированно достигающую цели.".to_owned()
        }
        poe2_solver::SolverError::NonConverged => {
            "Решатель не сошёлся за допустимое число итераций — проверьте веса модов и цены валюты.".to_owned()
        }
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let status = match &self {
            Self::BadRequest(_)
            | Self::Clipboard(_)
            | Self::Solver(poe2_solver::SolverError::InvalidInput(_))
            | Self::Data(poe2_data::DataError::Validation(_))
            | Self::Market(poe2_market::MarketError::InvalidInput(_)) => StatusCode::BAD_REQUEST,
            Self::NotFound(_) => StatusCode::NOT_FOUND,
            Self::AlreadyRunning(_) | Self::Conflict(_) => StatusCode::CONFLICT,
            Self::ServiceUnavailable(_) => StatusCode::SERVICE_UNAVAILABLE,
            Self::Unreachable(_)
            | Self::Solver(
                poe2_solver::SolverError::GoalUnreachable
                | poe2_solver::SolverError::SearchLimitReached,
            ) => StatusCode::UNPROCESSABLE_ENTITY,
            Self::Market(poe2_market::MarketError::RateLimited { .. }) => {
                StatusCode::TOO_MANY_REQUESTS
            }
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = ErrorBody {
            error: self.to_string(),
        };
        (status, Json(body)).into_response()
    }
}
