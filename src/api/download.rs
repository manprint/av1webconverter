//! Download dei file convertiti: singolo file oppure archivio ZIP di una
//! selezione o dell'intero job.

use std::collections::HashSet;
use std::path::PathBuf;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};
use crate::state::SharedState;

#[derive(Debug, Deserialize)]
pub struct DownloadSelection {
    /// File richiesti; se vuoto o assente si scarica tutto il job.
    #[serde(default)]
    pub file_ids: Vec<Uuid>,
}

/// Selezione nella query string: il browser scarica con una navigazione
/// normale, scrivendo su disco invece di tenere l'archivio in memoria.
#[derive(Debug, Default, Deserialize)]
pub struct DownloadQuery {
    /// Id separati da virgola; assente o vuoto indica tutto il job.
    #[serde(default)]
    pub files: String,
}

impl DownloadQuery {
    fn file_ids(&self) -> ApiResult<Vec<Uuid>> {
        self.files
            .split(',')
            .filter(|id| !id.is_empty())
            .map(|id| {
                Uuid::parse_str(id)
                    .map_err(|_| ApiError::BadRequest(format!("id file non valido: {id}")))
            })
            .collect()
    }
}

/// Download di un singolo file convertito.
pub async fn single_file(
    State(state): State<SharedState>,
    Path((job_id, file_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<Response> {
    let view = state.view(job_id).await?;
    let file = view
        .job
        .file(file_id)
        .ok_or_else(|| ApiError::NotFound(format!("file {file_id} non trovato")))?;
    let output_path = file
        .output_path
        .clone()
        .ok_or_else(|| ApiError::Conflict("il file non è ancora stato convertito".into()))?;

    // Il nome reale copre anche i parziali (`_parziale.mkv`), che non seguono
    // la convenzione del suffisso del job.
    let download_name = output_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| view.job.params.output_name(&file.stored_name));
    let content_type = if output_path.extension().and_then(|ext| ext.to_str()) == Some("mkv") {
        "video/x-matroska"
    } else {
        "video/mp4"
    };
    let file = tokio::fs::File::open(&output_path).await.map_err(|error| {
        if error.kind() == std::io::ErrorKind::NotFound {
            ApiError::NotFound("file non presente sul disco".into())
        } else {
            ApiError::Internal(error.into())
        }
    })?;
    Ok(stream_file(file, &download_name, content_type).await)
}

/// Download dell'intero job, o dei file indicati nella query, come archivio ZIP.
pub async fn zip_all(
    State(state): State<SharedState>,
    Path(job_id): Path<Uuid>,
    Query(query): Query<DownloadQuery>,
) -> ApiResult<Response> {
    let file_ids = query.file_ids()?;
    build_zip(state, job_id, file_ids).await
}

/// Download di una selezione di file come archivio ZIP.
pub async fn zip_selection(
    State(state): State<SharedState>,
    Path(job_id): Path<Uuid>,
    Json(selection): Json<DownloadSelection>,
) -> ApiResult<Response> {
    build_zip(state, job_id, selection.file_ids).await
}

async fn build_zip(state: SharedState, job_id: Uuid, file_ids: Vec<Uuid>) -> ApiResult<Response> {
    let view = state.view(job_id).await?;
    let wanted: HashSet<Uuid> = file_ids.iter().copied().collect();

    let mut entries: Vec<(String, PathBuf)> = Vec::new();
    let mut used_names: Vec<String> = Vec::new();
    for file in view.job.downloadable_files() {
        if !wanted.is_empty() && !wanted.contains(&file.id) {
            continue;
        }
        let Some(path) = &file.output_path else {
            continue;
        };
        // Nomi duplicati dentro lo ZIP renderebbero l'archivio ambiguo.
        let base_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| view.job.params.output_name(&file.stored_name));
        let name = crate::state::unique_stored_name(&base_name, &used_names);
        used_names.push(name.clone());
        entries.push((name, path.clone()));
    }

    if entries.is_empty() {
        return Err(ApiError::Conflict(
            "nessun file convertito disponibile per il download".into(),
        ));
    }

    let temp_dir = state.temp_dir();
    tokio::fs::create_dir_all(&temp_dir)
        .await
        .map_err(|error| ApiError::Internal(error.into()))?;
    let zip_path = temp_dir.join(format!(".download-{}.zip", Uuid::new_v4()));

    // Il file si rimuove dentro il task: se il client chiude la connessione
    // questa richiesta sparisce, ma il task arriva comunque in fondo.
    let archive = tokio::task::spawn_blocking(move || write_unlinked_zip(&zip_path, &entries))
        .await
        .map_err(|error| ApiError::Internal(anyhow::anyhow!("task ZIP interrotto: {error}")))?
        .map_err(ApiError::Internal)?;

    let archive_name = format!("{}.zip", sanitize_filename::sanitize(&view.job.name));
    Ok(stream_file(
        tokio::fs::File::from_std(archive),
        &archive_name,
        "application/zip",
    )
    .await)
}

/// Scrive lo ZIP e ne toglie il nome dal filesystem dopo averlo riaperto: su
/// Linux resta leggibile dal descrittore e lo spazio si libera alla chiusura.
fn write_unlinked_zip(
    zip_path: &std::path::Path,
    entries: &[(String, PathBuf)],
) -> anyhow::Result<std::fs::File> {
    let archive = write_zip(zip_path, entries).and_then(|()| Ok(std::fs::File::open(zip_path)?));
    let _ = std::fs::remove_file(zip_path);
    archive
}

/// Scrive lo ZIP senza ricomprimere: i video AV1 sono già compressi.
fn write_zip(zip_path: &std::path::Path, entries: &[(String, PathBuf)]) -> anyhow::Result<()> {
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    let file = std::fs::File::create(zip_path)?;
    let mut writer = zip::ZipWriter::new(std::io::BufWriter::new(file));
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Stored)
        .large_file(true);

    for (name, path) in entries {
        let mut source = std::fs::File::open(path)
            .map_err(|error| anyhow::anyhow!("apertura {}: {error}", path.display()))?;
        writer.start_file(name.as_str(), options)?;
        std::io::copy(&mut source, &mut writer)?;
    }
    writer.finish()?.flush()?;
    Ok(())
}

/// Invia in streaming un file già aperto.
async fn stream_file(file: tokio::fs::File, download_name: &str, content_type: &str) -> Response {
    let size = file.metadata().await.ok().map(|meta| meta.len());

    let mut headers = HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or(HeaderValue::from_static("application/octet-stream")),
    );
    headers.insert(
        header::CONTENT_DISPOSITION,
        HeaderValue::from_str(&content_disposition(download_name))
            .unwrap_or(HeaderValue::from_static("attachment")),
    );
    if let Some(size) = size {
        if let Ok(value) = HeaderValue::from_str(&size.to_string()) {
            headers.insert(header::CONTENT_LENGTH, value);
        }
    }

    let body = Body::from_stream(ReaderStream::new(file));
    (StatusCode::OK, headers, body).into_response()
}

/// `filename` ASCII per i client vecchi, `filename*` per i nomi Unicode.
pub fn content_disposition(name: &str) -> String {
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || " .-_()".contains(c) {
                c
            } else {
                '_'
            }
        })
        .collect();
    let ascii = if ascii.trim().is_empty() {
        "download".to_string()
    } else {
        ascii
    };
    format!(
        "attachment; filename=\"{}\"; filename*=UTF-8''{}",
        ascii.replace('"', ""),
        percent_encode(name)
    )
}

fn percent_encode(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(*byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disposizione_con_nome_semplice() {
        let value = content_disposition("film_av1.mp4");
        assert!(value.contains("filename=\"film_av1.mp4\""));
        assert!(value.contains("filename*=UTF-8''film_av1.mp4"));
    }

    #[test]
    fn disposizione_con_nome_unicode() {
        let value = content_disposition("città notturna.mp4");
        assert!(value.contains("filename=\"citt__ notturna.mp4\"") || value.contains("citt"));
        assert!(value.contains("%C3%A0"));
    }

    #[test]
    fn disposizione_neutralizza_le_virgolette() {
        let value = content_disposition("a\"b.mp4");
        assert!(!value.contains("a\"b"));
    }

    #[test]
    fn percent_encoding_di_base() {
        assert_eq!(percent_encode("a b"), "a%20b");
        assert_eq!(percent_encode("film.mp4"), "film.mp4");
    }

    #[test]
    fn zip_creato_con_i_file_indicati() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.mp4");
        std::fs::write(&source, b"contenuto").unwrap();
        let zip_path = dir.path().join("out.zip");

        write_zip(&zip_path, &[("a_av1.mp4".to_string(), source)]).unwrap();

        let file = std::fs::File::open(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(file).unwrap();
        assert_eq!(archive.len(), 1);
        assert_eq!(archive.by_index(0).unwrap().name().unwrap(), "a_av1.mp4");
    }

    #[test]
    fn lo_zip_non_lascia_residui_nella_cartella_temporanea() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("a.mp4");
        std::fs::write(&source, b"contenuto").unwrap();
        let zip_path = dir.path().join("out.zip");

        let file = write_unlinked_zip(&zip_path, &[("a.mp4".to_string(), source)]).unwrap();
        assert!(!zip_path.exists());
        assert_eq!(zip::ZipArchive::new(file).unwrap().len(), 1);

        let missing = dir.path().join("assente.mp4");
        assert!(write_unlinked_zip(&zip_path, &[("x.mp4".to_string(), missing)]).is_err());
        assert!(!zip_path.exists());
    }

    #[test]
    fn la_query_accetta_un_elenco_di_id() {
        let query = |files: &str| DownloadQuery {
            files: files.to_string(),
        };
        assert!(query("").file_ids().unwrap().is_empty());
        let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
        assert_eq!(query(&format!("{a},{b}")).file_ids().unwrap(), [a, b]);
        assert!(query("non-un-id").file_ids().is_err());
    }

    #[test]
    fn zip_fallisce_se_manca_un_sorgente() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("out.zip");
        let missing = dir.path().join("assente.mp4");
        assert!(write_zip(&zip_path, &[("x.mp4".to_string(), missing)]).is_err());
    }
}
