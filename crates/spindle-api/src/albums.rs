// Copyright (C) 2026 Robert Palmqvist
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::{Deserialize, Serialize};
use spindle_types::{Album, AlbumId, Track};

use crate::error::ApiError;
use crate::state::AppState;

/// `GET /albums/:id`'s response: the album plus its full track list, in
/// play order. A separate wire type rather than reusing `Album` — the
/// list endpoint deliberately stays track-free (DESIGN.md's `GET
/// /albums` is a browsing list, not the album's full detail), but
/// there's no reason a frontend viewing one album should need a second
/// round trip to get its tracklist.
#[derive(Serialize)]
pub struct AlbumDetail {
    #[serde(flatten)]
    pub album: Album,
    pub tracks: Vec<Track>,
}

#[derive(Deserialize)]
pub struct AlbumsQuery {
    artist: Option<String>,
    genre: Option<String>,
}

/// `?artist=`/`?genre=` case-insensitive exact-match filters. No
/// pagination: DESIGN.md mentions it, but a home library is hundreds of
/// albums, not millions — not worth the complexity until it actually is.
/// `spindle_library::Library` is a synchronous, blocking SQLite wrapper
/// (see `state.rs`) — every handler below does its actual DB work
/// inside `spawn_blocking` rather than directly on the async task, so a
/// slow query can't stall the tokio worker thread other requests (or
/// `GET /status`/`/ws`) are sharing it with.
pub async fn list_albums(
    State(state): State<Arc<AppState>>,
    Query(query): Query<AlbumsQuery>,
) -> Result<Json<Vec<Album>>, ApiError> {
    let albums = tokio::task::spawn_blocking(move || -> Result<Vec<Album>, ApiError> {
        let mut albums = state
            .library
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .db
            .list_albums()?;
        if let Some(artist) = &query.artist {
            albums.retain(|a| a.album_artist.eq_ignore_ascii_case(artist));
        }
        if let Some(genre) = &query.genre {
            albums.retain(|a| a.genre.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(genre)));
        }
        Ok(albums)
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok(Json(albums))
}

pub async fn get_album(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Json<AlbumDetail>, ApiError> {
    let album_id = AlbumId(id);
    let detail = tokio::task::spawn_blocking(move || -> Result<AlbumDetail, ApiError> {
        let library = state.library.lock().unwrap_or_else(|e| e.into_inner());
        let album = library.db.get_album(album_id)?.ok_or(ApiError::NotFound)?;
        let tracks = library.db.list_tracks_for_album(album_id)?;
        Ok(AlbumDetail { album, tracks })
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))??;
    Ok(Json(detail))
}

pub async fn get_album_art(
    State(state): State<Arc<AppState>>,
    Path(id): Path<i64>,
) -> Result<Response, ApiError> {
    let (path, mime) = tokio::task::spawn_blocking(move || -> Result<(String, String), ApiError> {
        let library = state.library.lock().unwrap_or_else(|e| e.into_inner());
        let album = library.db.get_album(AlbumId(id))?.ok_or(ApiError::NotFound)?;
        match (album.art_path, album.art_mime) {
            (Some(path), Some(mime)) => Ok((path, mime)),
            _ => Err(ApiError::NotFound),
        }
    })
    .await
    .map_err(|e| ApiError::Internal(e.to_string()))??;
    let bytes = tokio::fs::read(&path).await.map_err(|_| ApiError::NotFound)?;
    Ok(([(header::CONTENT_TYPE, mime)], bytes).into_response())
}
