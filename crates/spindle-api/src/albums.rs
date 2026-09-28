use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use spindle_types::{Album, AlbumId};
use serde::Deserialize;

use crate::error::ApiError;
use crate::state::AppState;

#[derive(Deserialize)]
pub struct AlbumsQuery {
    artist: Option<String>,
    genre: Option<String>,
}

/// `?artist=`/`?genre=` case-insensitive exact-match filters. No
/// pagination: DESIGN.md mentions it, but a home library is hundreds of
/// albums, not millions — not worth the complexity until it actually is.
pub async fn list_albums(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AlbumsQuery>,
) -> Result<Json<Vec<Album>>, ApiError> {
    let mut albums = state.library.lock().unwrap().db.list_albums()?;
    if let Some(artist) = &query.artist {
        albums.retain(|a| a.album_artist.eq_ignore_ascii_case(artist));
    }
    if let Some(genre) = &query.genre {
        albums.retain(|a| a.genre.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(genre)));
    }
    Ok(Json(albums))
}

pub async fn get_album(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<Album>, ApiError> {
    let album = state.library.lock().unwrap().db.get_album(AlbumId(id))?.ok_or(ApiError::NotFound)?;
    Ok(Json(album))
}

pub async fn get_album_art(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let (path, mime) = {
        let library = state.library.lock().unwrap();
        let album = library.db.get_album(AlbumId(id))?.ok_or(ApiError::NotFound)?;
        match (album.art_path, album.art_mime) {
            (Some(path), Some(mime)) => (path, mime),
            _ => return Err(ApiError::NotFound),
        }
    };
    let bytes = tokio::fs::read(&path).await.map_err(|_| ApiError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response())
}
