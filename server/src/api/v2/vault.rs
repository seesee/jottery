use axum::{extract::State, Json};
use std::sync::Arc;

use crate::{
    api::extractors::AuthClient, db::VaultRepository, error::AppResult, models::VaultResponse,
    AppState,
};

/// Where the account stands, its wrapped key, and any move in progress.
pub async fn get_vault(
    State(state): State<Arc<AppState>>,
    AuthClient(client): AuthClient,
) -> AppResult<Json<VaultResponse>> {
    // One transaction, so that the vault and the move are of the same moment
    let mut tx = state.pool.begin().await?;
    let vault = VaultRepository::get(&mut tx, &client.user_id).await?;
    let in_progress =
        VaultRepository::current_move(&mut tx, &client.user_id, &client.client_id).await?;

    Ok(Json(VaultResponse { vault, in_progress }))
}
