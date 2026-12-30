pub mod auth_settings_cores_admin;
pub mod og_seo;
pub mod roms_builds;
pub mod roms_list;
pub mod rooms;
pub mod saves;

use axum::Router;

use crate::state::AppState;

pub fn api_router() -> Router<AppState> {
    Router::new()
        .merge(auth_settings_cores_admin::router())
        .merge(og_seo::router())
        .merge(roms_list::router())
        .merge(roms_builds::router())
        .merge(saves::router())
        .merge(rooms::router())
}
