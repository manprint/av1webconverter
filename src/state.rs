//! Stato condiviso dell'applicazione: registro dei job, persistenza, eventi.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tokio::sync::{watch, RwLock};
use uuid::Uuid;

use crate::config::{Config, EncodingParams};
use crate::error::{ApiError, ApiResult};
use crate::events::{Event, EventBus};
use crate::ffmpeg::encode::GRACEFUL_STOP_TIMEOUT;
use crate::joblog::JobLogs;
use crate::models::{FileStatus, Job, JobFile, JobStatus, JobView, Progress};
use crate::slack::SlackNotifier;
use crate::store::JobStore;

/// Attesa massima dello stop: ffmpeg ha il tempo di finalizzare il Matroska
/// (vedi `GRACEFUL_STOP_TIMEOUT`) prima che la risposta HTTP torni.
const STOP_WAIT: std::time::Duration =
    std::time::Duration::from_secs(GRACEFUL_STOP_TIMEOUT.as_secs() + 10);

/// Prefissi dei file creati in `temp_dir`: conversioni, caricamenti e ZIP.
const TEMP_PREFIXES: &[&str] = &[".av1-", ".h264-", ".upload-", ".download-"];

/// Stato runtime di un job: la parte serializzabile più il canale di stop.
#[derive(Debug)]
pub struct JobHandle {
    pub id: Uuid,
    pub job: RwLock<Job>,
    /// `true` chiede l'interruzione: i processi ffmpeg attivi vengono terminati.
    pub cancel_tx: watch::Sender<bool>,
    /// Canali di stop dei singoli file in conversione, per fermarne uno senza
    /// interrompere il job.
    file_cancels: Mutex<HashMap<Uuid, watch::Sender<bool>>>,
    /// Evita di avviare due worker sullo stesso job.
    pub worker_running: AtomicBool,
    /// Serializza le scritture del JSON del job. `true` quando il job è stato
    /// eliminato: un salvataggio in ritardo non deve farlo riapparire su disco.
    persist_lock: tokio::sync::Mutex<bool>,
    /// Serializza la registrazione dei caricamenti: il nome su disco va scelto e
    /// occupato senza che un'altra richiesta scelga lo stesso.
    upload_lock: tokio::sync::Mutex<()>,
}

impl JobHandle {
    fn new(job: Job) -> Arc<Self> {
        let (cancel_tx, _) = watch::channel(false);
        Arc::new(Self {
            id: job.id,
            job: RwLock::new(job),
            cancel_tx,
            file_cancels: Mutex::new(HashMap::new()),
            worker_running: AtomicBool::new(false),
            persist_lock: tokio::sync::Mutex::new(false),
            upload_lock: tokio::sync::Mutex::new(()),
        })
    }

    pub fn cancel_rx(&self) -> watch::Receiver<bool> {
        self.cancel_tx.subscribe()
    }

    /// Registra il canale di stop di un file. Se il job è già stato fermato il
    /// canale nasce con `true`, così il file non parte.
    pub fn register_file_cancel(
        &self,
        file_id: Uuid,
    ) -> (FileCancelGuard<'_>, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(self.is_stop_requested());
        self.file_cancels
            .lock()
            .expect("lock dei canali di stop per file")
            .insert(file_id, tx);
        (
            FileCancelGuard {
                handle: self,
                file_id,
            },
            rx,
        )
    }

    /// Chiede lo stop del solo file indicato. `false` se non è in conversione.
    pub fn request_file_stop(&self, file_id: Uuid) -> bool {
        self.file_cancels
            .lock()
            .expect("lock dei canali di stop per file")
            .get(&file_id)
            .is_some_and(|tx| {
                tx.send_replace(true);
                true
            })
    }

    pub fn request_stop(&self) {
        self.cancel_tx.send_replace(true);
        for tx in self
            .file_cancels
            .lock()
            .expect("lock dei canali di stop per file")
            .values()
        {
            let _ = tx.send(true);
        }
    }

    pub fn is_stop_requested(&self) -> bool {
        *self.cancel_tx.borrow()
    }

    /// Riarma il canale di stop prima di un nuovo avvio.
    pub fn reset_stop(&self) {
        self.cancel_tx.send_replace(false);
        self.file_cancels
            .lock()
            .expect("lock dei canali di stop per file")
            .clear();
    }
}

/// Deregistra il canale di stop del file quando la conversione termina.
pub struct FileCancelGuard<'a> {
    handle: &'a JobHandle,
    file_id: Uuid,
}

impl Drop for FileCancelGuard<'_> {
    fn drop(&mut self) {
        self.handle
            .file_cancels
            .lock()
            .expect("lock dei canali di stop per file")
            .remove(&self.file_id);
    }
}

pub struct AppState {
    pub config: Config,
    pub store: JobStore,
    pub logs: Arc<JobLogs>,
    pub events: EventBus,
    pub slack: SlackNotifier,
    jobs: RwLock<HashMap<Uuid, Arc<JobHandle>>>,
}

pub type SharedState = Arc<AppState>;

impl AppState {
    /// Costruisce lo stato e ricarica i job già presenti su disco.
    pub async fn new(config: Config) -> Result<SharedState> {
        let store = JobStore::new(&config.paths.data_dir)?;
        let logs = JobLogs::new(&config.paths.log_dir, config.jobs.log_buffer_lines);
        let slack = SlackNotifier::new(config.slack.clone());
        let state = Arc::new(Self {
            config,
            store,
            logs,
            events: EventBus::default(),
            slack,
            jobs: RwLock::new(HashMap::new()),
        });
        state.restore_jobs().await?;
        state.remove_stale_temp_files().await;
        Ok(state)
    }

    /// Un job che risulta in esecuzione dopo un riavvio non ha più il processo
    /// ffmpeg corrispondente: i file interrotti tornano in attesa e il job può
    /// essere riavviato dall'utente.
    async fn restore_jobs(&self) -> Result<()> {
        let mut restored = self.store.load_all().await?;
        let mut handles = self.jobs.write().await;
        for job in &mut restored {
            let mut changed = false;
            for file in &mut job.files {
                if file.status == FileStatus::Running {
                    file.status = FileStatus::Pending;
                    file.progress = Progress::default();
                    file.started_at = None;
                    changed = true;
                }
            }
            if job.status == JobStatus::Running {
                job.status = JobStatus::Pending;
                job.error = Some("interrotto dal riavvio del servizio".to_string());
                changed = true;
            }
            if changed {
                self.store.save(job).await?;
                tracing::warn!(job_id = %job.id, name = %job.name, "job ripristinato in stato pending dopo un riavvio");
            }
            handles.insert(job.id, JobHandle::new(job.clone()));
        }
        tracing::info!(count = handles.len(), "job ricaricati da disco");
        Ok(())
    }

    /// All'avvio nessuna conversione, upload o ZIP è in corso: ciò che resta
    /// nella cartella temporanea viene da un arresto brusco e occuperebbe spazio
    /// per sempre. Si toccano solo i nomi generati dall'applicazione.
    async fn remove_stale_temp_files(&self) {
        let Ok(mut entries) = tokio::fs::read_dir(self.temp_dir()).await else {
            return;
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let name = entry.file_name().to_string_lossy().into_owned();
            if TEMP_PREFIXES.iter().any(|prefix| name.starts_with(prefix)) {
                tracing::info!(file = %name, "rimosso file temporaneo di un'esecuzione precedente");
                remove_file_if_present(&entry.path()).await;
            }
        }
    }

    // -- percorsi -----------------------------------------------------------

    pub fn job_input_dir(&self, job_id: Uuid) -> PathBuf {
        self.config.paths.input_dir.join(job_id.to_string())
    }

    pub fn job_output_dir(&self, job_id: Uuid) -> PathBuf {
        self.config.paths.output_dir.join(job_id.to_string())
    }

    pub fn temp_dir(&self) -> PathBuf {
        self.config.paths.data_dir.join("tmp")
    }

    // -- accesso ai job -----------------------------------------------------

    pub async fn handle(&self, job_id: Uuid) -> ApiResult<Arc<JobHandle>> {
        self.jobs
            .read()
            .await
            .get(&job_id)
            .cloned()
            .ok_or_else(|| ApiError::NotFound(format!("job {job_id} non trovato")))
    }

    pub async fn list_views(&self) -> Vec<JobView> {
        let handles: Vec<Arc<JobHandle>> = self.jobs.read().await.values().cloned().collect();
        let mut views = Vec::with_capacity(handles.len());
        for handle in handles {
            views.push(JobView::from(&*handle.job.read().await));
        }
        // Ordine dal più recente al più vecchio.
        views.sort_by_key(|view| std::cmp::Reverse(view.job.created_at));
        views
    }

    pub async fn view(&self, job_id: Uuid) -> ApiResult<JobView> {
        let handle = self.handle(job_id).await?;
        let guard = handle.job.read().await;
        Ok(JobView::from(&*guard))
    }

    // -- mutazioni ----------------------------------------------------------

    /// Applica una modifica al job, la persiste e notifica il frontend.
    pub async fn mutate<F, T>(&self, job_id: Uuid, mutation: F) -> ApiResult<T>
    where
        F: FnOnce(&mut Job) -> ApiResult<T>,
    {
        let handle = self.handle(job_id).await?;
        let result = mutation(&mut *handle.job.write().await)?;
        self.persist_and_publish(&handle).await;
        Ok(result)
    }

    /// Salva il job e ne pubblica lo snapshot.
    ///
    /// Lo stato si legge dentro il lock di scrittura: con più richieste o più
    /// conversioni simultanee uno snapshot preso prima potrebbe arrivare su disco
    /// (o al frontend) dopo uno più recente e sostituirlo.
    pub async fn persist_and_publish(&self, handle: &JobHandle) {
        let deleted = handle.persist_lock.lock().await;
        if *deleted {
            return;
        }
        let job = handle.job.read().await.clone();
        if let Err(error) = self.store.save(&job).await {
            tracing::error!(job_id = %job.id, error = %format!("{error:#}"), "persistenza job fallita");
        }
        self.events.publish(Event::JobUpdated {
            job: Box::new(JobView::from(&job)),
        });
    }

    pub async fn create_job(
        &self,
        name: String,
        params: EncodingParams,
        concurrency: usize,
    ) -> ApiResult<JobView> {
        let job = Job::new(name, params, concurrency);
        tokio::fs::create_dir_all(self.job_input_dir(job.id))
            .await
            .context("creazione cartella di input del job")?;
        tokio::fs::create_dir_all(self.job_output_dir(job.id))
            .await
            .context("creazione cartella di output del job")?;

        let view = JobView::from(&job);
        let handle = JobHandle::new(job.clone());
        self.jobs.write().await.insert(job.id, handle.clone());
        self.persist_and_publish(&handle).await;
        tracing::info!(job_id = %job.id, name = %job.name, "job creato");
        Ok(view)
    }

    /// Rimuove il job e tutti i suoi file: input, output e log.
    pub async fn delete_job(&self, job_id: Uuid) -> ApiResult<()> {
        let handle = self.handle(job_id).await?;

        // Prima si interrompe il lavoro in corso, poi si cancella.
        handle.request_stop();
        let file_ids: Vec<Uuid> = {
            let job = handle.job.read().await;
            job.files.iter().map(|file| file.id).collect()
        };
        self.wait_worker_stopped(&handle).await;

        self.jobs.write().await.remove(&job_id);
        *handle.persist_lock.lock().await = true;
        // Un caricamento in corso finisce prima di svuotare le cartelle.
        let _uploads = handle.upload_lock.lock().await;
        remove_dir_if_present(&self.job_input_dir(job_id)).await;
        remove_dir_if_present(&self.job_output_dir(job_id)).await;
        self.logs.purge_job(job_id, &file_ids).await;
        if let Err(error) = self.store.delete(job_id).await {
            tracing::error!(%job_id, error = %format!("{error:#}"), "rimozione stato job fallita");
        }
        self.events.publish(Event::JobDeleted { job_id });
        tracing::info!(%job_id, "job eliminato con i relativi file");
        Ok(())
    }

    /// Attende che il worker si accorga della richiesta di stop, con un tetto
    /// massimo: la cancellazione non deve poter bloccare la richiesta HTTP.
    pub async fn wait_worker_stopped(&self, handle: &JobHandle) {
        let deadline = tokio::time::Instant::now() + STOP_WAIT;
        while tokio::time::Instant::now() < deadline {
            if !handle.worker_running.load(Ordering::SeqCst) {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        tracing::warn!(job_id = %handle.id, "worker ancora attivo dopo l'attesa di stop");
    }

    /// Registra un file caricato. Il nome su disco è ripulito e reso univoco.
    pub async fn add_uploaded_file(
        &self,
        job_id: Uuid,
        original_name: &str,
        temp_path: &Path,
        size_bytes: u64,
    ) -> ApiResult<JobFile> {
        let handle = self.handle(job_id).await?;
        let _upload = handle.upload_lock.lock().await;
        // Il job può essere stato eliminato mentre si attendeva il lock.
        self.handle(job_id).await?;

        let existing: Vec<String> = {
            let job = handle.job.read().await;
            reject_upload_while_running(&job)?;
            job.files
                .iter()
                .map(|file| file.stored_name.clone())
                .collect()
        };
        let input_dir = self.job_input_dir(job_id);
        tokio::fs::create_dir_all(&input_dir)
            .await
            .context("creazione cartella di input del job")?;
        let stored_name = unique_stored_name(original_name, &existing);
        let input_path = input_dir.join(&stored_name);

        move_file_on_disk(temp_path, &input_path)
            .await
            .context("spostamento del file caricato nella cartella di input")?;

        let file = JobFile::new(
            original_name.to_string(),
            stored_name,
            input_path.clone(),
            size_bytes,
        );
        let registered = file.clone();
        let added = self
            .mutate(job_id, move |job| {
                reject_upload_while_running(job)?;
                // Un job già terminato che riceve nuovi file torna disponibile.
                if job.status.is_terminal() {
                    job.status = JobStatus::Pending;
                    job.finished_at = None;
                    job.error = None;
                }
                job.files.push(file);
                Ok(())
            })
            .await;
        if let Err(error) = added {
            remove_file_if_present(&input_path).await;
            return Err(error);
        }
        Ok(registered)
    }

    pub async fn remove_file(&self, job_id: Uuid, file_id: Uuid) -> ApiResult<()> {
        let file = self
            .mutate(job_id, move |job| {
                let index = job
                    .files
                    .iter()
                    .position(|file| file.id == file_id)
                    .ok_or_else(|| ApiError::NotFound(format!("file {file_id} non trovato")))?;
                if job.files[index].status == FileStatus::Running {
                    return Err(ApiError::Conflict(
                        "il file è in conversione: fermare il job prima di rimuoverlo".into(),
                    ));
                }
                Ok(job.files.remove(index))
            })
            .await?;

        remove_file_if_present(&file.input_path).await;
        if let Some(output_path) = &file.output_path {
            remove_file_if_present(output_path).await;
        }
        self.logs.purge_file(job_id, file_id).await;
        Ok(())
    }

    /// Sposta un file nella posizione indicata dell'elenco del job: l'ordine
    /// dell'elenco è quello in cui il worker avvia le conversioni.
    pub async fn move_file(&self, job_id: Uuid, file_id: Uuid, position: usize) -> ApiResult<()> {
        self.mutate(job_id, move |job| {
            if job.status == JobStatus::Running {
                return Err(ApiError::Conflict(
                    "l'ordine non è modificabile mentre il job è in esecuzione".into(),
                ));
            }
            let index = job
                .files
                .iter()
                .position(|file| file.id == file_id)
                .ok_or_else(|| ApiError::NotFound(format!("file {file_id} non trovato")))?;
            let target = position.min(job.files.len().saturating_sub(1));
            if index != target {
                let file = job.files.remove(index);
                job.files.insert(target, file);
            }
            Ok(())
        })
        .await?;
        Ok(())
    }

    /// Ordina per nome (senza distinguere maiuscole) i file di un upload, che
    /// restano in coda all'elenco. I file già presenti non cambiano posizione.
    pub async fn sort_batch_by_name(&self, job_id: Uuid, batch: &[Uuid]) -> ApiResult<()> {
        if batch.len() < 2 {
            return Ok(());
        }
        let batch = batch.to_vec();
        self.mutate(job_id, move |job| {
            let (mut incoming, existing): (Vec<JobFile>, Vec<JobFile>) =
                std::mem::take(&mut job.files)
                    .into_iter()
                    .partition(|file| batch.contains(&file.id));
            incoming.sort_by_cached_key(|file| {
                (
                    file.original_name.to_lowercase(),
                    file.original_name.clone(),
                )
            });
            job.files = existing;
            job.files.extend(incoming);
            Ok(())
        })
        .await
    }
}

/// L'elenco dei file di un job in esecuzione è già in mano al worker.
pub fn reject_upload_while_running(job: &Job) -> ApiResult<()> {
    if job.status == JobStatus::Running {
        return Err(ApiError::Conflict(
            "non si possono aggiungere file a un job in esecuzione".into(),
        ));
    }
    Ok(())
}

/// Nome sicuro e univoco per il filesystem, preservando l'estensione.
///
/// L'unicità vale sul nome senza estensione: l'output la sostituisce, quindi
/// `film.mkv` e `film.mp4` finirebbero entrambi in `film_av1.mp4`.
pub fn unique_stored_name(original_name: &str, existing: &[String]) -> String {
    // Gli upload di cartelle arrivano con il percorso relativo nel nome.
    let base = original_name
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(original_name);
    let sanitized = sanitize_filename::sanitize(base);
    let sanitized = if sanitized.trim().is_empty() {
        "video".to_string()
    } else {
        sanitized
    };

    let (stem, extension) = match sanitized.rsplit_once('.') {
        Some((stem, extension)) if !stem.is_empty() => (stem.to_string(), format!(".{extension}")),
        _ => (sanitized.clone(), String::new()),
    };

    let mut candidate = stem.clone();
    let mut counter = 1;
    while existing.iter().any(|name| file_stem(name) == candidate) {
        candidate = format!("{stem}_{counter}");
        counter += 1;
    }
    format!("{candidate}{extension}")
}

/// Nome senza l'ultima estensione, come lo calcola il nome dell'output.
fn file_stem(name: &str) -> &str {
    name.rsplit_once('.')
        .map(|(stem, _)| stem)
        .filter(|stem| !stem.is_empty())
        .unwrap_or(name)
}

/// Nome dell'output convertito, con il suffisso scelto per il job.
pub fn output_name_for(stored_name: &str, suffix: &str) -> String {
    output_name_with_extension(stored_name, suffix, "mp4")
}

/// Come `output_name_for`, con l'estensione del contenitore scelto.
pub fn output_name_with_extension(stored_name: &str, suffix: &str, extension: &str) -> String {
    format!("{}{suffix}.{extension}", file_stem(stored_name))
}

/// Sposta un file, anche fra filesystem diversi.
///
/// `rename` fallisce se le cartelle di lavoro sono su volumi separati: in quel
/// caso si copia accanto alla destinazione e si rinomina lì, così il percorso
/// finale compare solo completo.
pub async fn move_file_on_disk(from: &Path, to: &Path) -> std::io::Result<()> {
    match tokio::fs::rename(from, to).await {
        Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {}
        other => return other,
    }
    let mut partial_name = std::ffi::OsString::from(".");
    partial_name.push(to.file_name().unwrap_or_default());
    partial_name.push(".tmp");
    let partial = to.with_file_name(partial_name);
    let copied = async {
        tokio::fs::copy(from, &partial).await?;
        tokio::fs::rename(&partial, to).await
    }
    .await;
    if copied.is_err() {
        remove_file_if_present(&partial).await;
        return copied;
    }
    remove_file_if_present(from).await;
    Ok(())
}

pub async fn remove_dir_if_present(path: &Path) {
    if let Err(error) = tokio::fs::remove_dir_all(path).await {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(path = %path.display(), %error, "rimozione cartella fallita");
        }
    }
}

pub async fn remove_file_if_present(path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await {
        if error.kind() != std::io::ErrorKind::NotFound {
            tracing::warn!(path = %path.display(), %error, "rimozione file fallita");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lo_stop_di_un_file_non_ferma_il_job() {
        let handle = JobHandle::new(Job::new("test".into(), EncodingParams::default(), 1));
        let file_id = Uuid::new_v4();
        let (_guard, rx) = handle.register_file_cancel(file_id);
        assert!(!*rx.borrow());
        assert!(handle.request_file_stop(file_id));
        assert!(*rx.borrow());
        assert!(!handle.is_stop_requested());
    }

    #[test]
    fn lo_stop_del_job_ferma_anche_i_file_attivi() {
        let handle = JobHandle::new(Job::new("test".into(), EncodingParams::default(), 1));
        let (_guard, rx) = handle.register_file_cancel(Uuid::new_v4());
        handle.request_stop();
        assert!(*rx.borrow());
        assert!(handle.is_stop_requested());
    }

    #[test]
    fn nome_ripulito_dai_percorsi() {
        assert_eq!(unique_stored_name("cartella/film.mp4", &[]), "film.mp4");
        assert_eq!(
            unique_stored_name("a/b/c/serie - ep1.mp4", &[]),
            "serie - ep1.mp4"
        );
    }

    #[test]
    fn nome_ripulito_dal_path_traversal() {
        let name = unique_stored_name("../../etc/passwd", &[]);
        assert!(!name.contains(".."));
        assert!(!name.contains('/'));
        assert_eq!(name, "passwd");
    }

    #[test]
    fn nome_reso_univoco() {
        let existing = vec!["film.mp4".to_string(), "film_1.mp4".to_string()];
        assert_eq!(unique_stored_name("film.mp4", &existing), "film_2.mp4");
    }

    #[test]
    fn stesso_nome_con_estensione_diversa_non_condivide_l_output() {
        let existing = vec!["film.mkv".to_string()];
        let stored = unique_stored_name("film.mp4", &existing);
        assert_eq!(stored, "film_1.mp4");
        assert_ne!(
            output_name_for(&stored, "_av1"),
            output_name_for("film.mkv", "_av1")
        );
    }

    #[test]
    fn nome_vuoto_ha_un_fallback() {
        assert_eq!(unique_stored_name("///", &[]), "video");
    }

    #[test]
    fn nome_di_output_con_suffisso_configurabile() {
        assert_eq!(output_name_for("film.mp4", "_av1"), "film_av1.mp4");
        assert_eq!(
            output_name_for("film.parte.1.mkv", "_convertito"),
            "film.parte.1_convertito.mp4"
        );
        assert_eq!(
            output_name_for("senzaestensione", ""),
            "senzaestensione.mp4"
        );
    }

    #[tokio::test]
    async fn ciclo_di_vita_di_un_job() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.input_dir = dir.path().join("in");
        config.paths.output_dir = dir.path().join("out");
        config.paths.data_dir = dir.path().join("data");
        config.paths.log_dir = dir.path().join("logs");
        config.prepare_directories().unwrap();

        let state = AppState::new(config).await.unwrap();
        let view = state
            .create_job("prova".into(), EncodingParams::default(), 1)
            .await
            .unwrap();
        assert_eq!(state.list_views().await.len(), 1);
        assert!(state.job_input_dir(view.job.id).exists());

        state.delete_job(view.job.id).await.unwrap();
        assert!(state.list_views().await.is_empty());
        assert!(!state.job_input_dir(view.job.id).exists());
        assert!(state.view(view.job.id).await.is_err());
    }

    #[tokio::test]
    async fn i_job_in_esecuzione_tornano_pending_al_riavvio() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.input_dir = dir.path().join("in");
        config.paths.output_dir = dir.path().join("out");
        config.paths.data_dir = dir.path().join("data");
        config.paths.log_dir = dir.path().join("logs");
        config.prepare_directories().unwrap();

        let store = JobStore::new(&config.paths.data_dir).unwrap();
        let mut job = Job::new("interrotto".into(), EncodingParams::default(), 1);
        job.status = JobStatus::Running;
        let mut file = JobFile::new(
            "a.mp4".into(),
            "a.mp4".into(),
            PathBuf::from("/tmp/a.mp4"),
            1,
        );
        file.status = FileStatus::Running;
        file.progress.percent = 42.0;
        job.files.push(file);
        store.save(&job).await.unwrap();

        let state = AppState::new(config).await.unwrap();
        let view = state.view(job.id).await.unwrap();
        assert_eq!(view.job.status, JobStatus::Pending);
        assert_eq!(view.job.files[0].status, FileStatus::Pending);
        assert_eq!(view.job.files[0].progress.percent, 0.0);
    }

    #[tokio::test]
    async fn il_blocco_caricato_si_ordina_per_nome_senza_toccare_il_resto() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.input_dir = dir.path().join("in");
        config.paths.output_dir = dir.path().join("out");
        config.paths.data_dir = dir.path().join("data");
        config.paths.log_dir = dir.path().join("logs");
        config.prepare_directories().unwrap();

        let state = AppState::new(config).await.unwrap();
        let job_id = state
            .create_job("nomi".into(), EncodingParams::default(), 1)
            .await
            .unwrap()
            .job
            .id;
        let (zeta, incoming) = state
            .mutate(job_id, |job| {
                let zeta =
                    JobFile::new("zeta.mp4".into(), "zeta.mp4".into(), PathBuf::from("z"), 1);
                let mut incoming = Vec::new();
                for name in ["c.mp4", "B.mp4", "a.mp4"] {
                    incoming.push(JobFile::new(
                        name.into(),
                        name.into(),
                        PathBuf::from(name),
                        1,
                    ));
                }
                let ids: Vec<Uuid> = incoming.iter().map(|file| file.id).collect();
                job.files.push(zeta.clone());
                job.files.extend(incoming);
                Ok((zeta.id, ids))
            })
            .await
            .unwrap();

        state.sort_batch_by_name(job_id, &incoming).await.unwrap();
        let nomi: Vec<String> = state
            .view(job_id)
            .await
            .unwrap()
            .job
            .files
            .iter()
            .map(|file| file.original_name.clone())
            .collect();
        assert_eq!(nomi, vec!["zeta.mp4", "a.mp4", "B.mp4", "c.mp4"]);
        assert_eq!(state.view(job_id).await.unwrap().job.files[0].id, zeta);
    }

    #[tokio::test]
    async fn l_ordine_dei_file_si_cambia_solo_a_job_fermo() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.input_dir = dir.path().join("in");
        config.paths.output_dir = dir.path().join("out");
        config.paths.data_dir = dir.path().join("data");
        config.paths.log_dir = dir.path().join("logs");
        config.prepare_directories().unwrap();

        let state = AppState::new(config).await.unwrap();
        let view = state
            .create_job("ordine".into(), EncodingParams::default(), 1)
            .await
            .unwrap();
        let job_id = view.job.id;
        let ids = state
            .mutate(job_id, |job| {
                let mut ids = Vec::new();
                for name in ["a.mp4", "b.mp4", "c.mp4"] {
                    let file = JobFile::new(name.into(), name.into(), PathBuf::from(name), 1);
                    ids.push(file.id);
                    job.files.push(file);
                }
                Ok(ids)
            })
            .await
            .unwrap();

        state.move_file(job_id, ids[2], 0).await.unwrap();
        let ordine: Vec<Uuid> = state
            .view(job_id)
            .await
            .unwrap()
            .job
            .files
            .iter()
            .map(|file| file.id)
            .collect();
        assert_eq!(ordine, vec![ids[2], ids[0], ids[1]]);

        // Una posizione oltre la fine viene limitata all'ultimo posto.
        state.move_file(job_id, ids[2], 99).await.unwrap();
        let ultimo = state
            .view(job_id)
            .await
            .unwrap()
            .job
            .files
            .last()
            .unwrap()
            .id;
        assert_eq!(ultimo, ids[2]);

        state
            .mutate(job_id, |job| {
                job.status = JobStatus::Running;
                Ok(())
            })
            .await
            .unwrap();
        let error = state.move_file(job_id, ids[2], 0).await.unwrap_err();
        assert!(matches!(error, ApiError::Conflict(_)));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn i_salvataggi_concorrenti_lasciano_su_disco_l_ultimo_stato() {
        let (_dir, state) = stato_di_prova().await;
        let view = state
            .create_job("concorrente".into(), EncodingParams::default(), 1)
            .await
            .unwrap();
        for _ in 0..20 {
            let modifiche = (0..16).map(|_| {
                let state = state.clone();
                let id = view.job.id;
                tokio::spawn(async move {
                    state
                        .mutate(id, |job| {
                            job.concurrency += 1;
                            Ok(())
                        })
                        .await
                        .unwrap();
                })
            });
            futures::future::join_all(modifiche).await;
            let in_memoria = state.view(view.job.id).await.unwrap().job.concurrency;
            let su_disco = state.store.load_all().await.unwrap();
            assert_eq!(su_disco.len(), 1, "JSON del job illeggibile");
            assert_eq!(su_disco[0].concurrency, in_memoria);
        }
    }

    async fn stato_di_prova() -> (tempfile::TempDir, SharedState) {
        let dir = tempfile::tempdir().unwrap();
        let mut config = Config::default();
        config.paths.input_dir = dir.path().join("in");
        config.paths.output_dir = dir.path().join("out");
        config.paths.data_dir = dir.path().join("data");
        config.paths.log_dir = dir.path().join("logs");
        config.prepare_directories().unwrap();
        let state = AppState::new(config).await.unwrap();
        (dir, state)
    }
}
