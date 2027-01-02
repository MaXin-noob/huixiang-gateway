use crate::state::AppState;
use axum::{Json, extract::State};
use serde_json::{Value, json};

pub async fn auth(State(state): State<AppState>) -> Json<Value> {
    Json(json!({"required": state.access.token_required()}))
}
