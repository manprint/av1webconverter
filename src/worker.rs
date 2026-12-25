//! Esecuzione dei job: per ogni file probe, codifica AV1, remux MP4.
//!
//! I file di un job vengono elaborati nell'ordine di caricamento, con un numero
//! di conversioni simultanee pari a `job.concurrency` (default 1: il prossimo
//! file parte al termine del precedente).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::{Context, Result};
use futures::StreamExt;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::config::{fps_plausibile, Codec, EncodingMode, EncodingParams};
use crate::error::{ApiError, ApiResult};
use crate::events::Event;
use crate::ffmpeg::encode::{
    build_crf_args, build_remux_args, build_two_pass_args, color_tag_filter, compute_video_bitrate,
    run_ffmpeg, total_passes, FfmpegEvent, RunOutcome,
};
use crate::ffmpeg::h264::{build_h264_args, scale_filter as h264_scale_filter};
use crate::ffmpeg::probe::{probe, MediaInfo};
use crate::ffmpeg::progress::{format_clock, format_progress_line, format_size, ProgressParser};
use crate::ffmpeg::vmaf::{
    build_probe_args, build_vmaf_args, crf_da_testare, modello_vmaf_effettivo, parse_vmaf_log,
    righe_riepilogo, scegli_crf, segmenti_da_analizzare, SondaRequest, VmafRequest,
};
use crate::models::{
    FileStatus, JobCounts, JobStatus, RisultatoCrf, SegmentoAnalisiPersistito, VmafAnalysis,
    VmafMeasurement,
};
use crate::state::{move_file_on_disk, remove_file_if_present, JobHandle, SharedState};

/// Avvia il worker del job in background.
///
/// Fallisce se il job è già in esecuzione o se non ci sono file da convertire.
pub async fn start_job(state: SharedState, job_id: Uuid) -> ApiResult<()> {
    start_selected(state, job_id, None).await
}

/// Avvia la conversione del solo file indicato: gli altri file restano in attesa.
pub async fn start_file(state: SharedState, job_id: Uuid, file_id: Uuid) -> ApiResult<()> {
    start_selected(state, job_id, Some(file_id)).await
}

async fn start_selected(state: SharedState, job_id: Uuid, only: Option<Uuid>) -> ApiResult<()> {
    let handle = state.handle(job_id).await?;

    {
        let job = handle.job.read().await;
        if job.status == JobStatus::Running {
            return Err(ApiError::Conflict("il job è già in esecuzione".into()));
        }
        if let Some(file_id) = only {
            let file = job
                .file(file_id)
                .ok_or_else(|| ApiError::NotFound(format!("file {file_id} non trovato")))?;
            if file.status != FileStatus::Pending {
                return Err(ApiError::Conflict(
                    "il file non è in attesa di conversione".into(),
                ));
            }
        }
        if job.files.is_empty() {
            return Err(ApiError::BadRequest(
                "il job non contiene file da convertire".into(),
            ));
        }
        if !job
            .files
            .iter()
            .any(|file| file.status == FileStatus::Pending)
        {
            return Err(ApiError::Conflict(
                "nessun file in attesa: tutti i file sono già stati elaborati".into(),
            ));
        }
    }

    if handle
        .worker_running
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return Err(ApiError::Conflict("il job è già in esecuzione".into()));
    }
    let running = RunningGuard(handle.clone());
    handle.reset_stop();

    // Lo stato `running` viene scritto prima di restituire la risposta: il
    // frontend abilita il pulsante Ferma sulla JobView ricevuta da `start`.
    {
        let mut job = handle.job.write().await;
        job.status = JobStatus::Running;
        job.error = None;
        job.finished_at = None;
        if job.started_at.is_none() {
            job.started_at = Some(OffsetDateTime::now_utc());
        }
    }
    // Nessun await fra lo stato `running` e l'avvio del task: se il client chiude
    // la connessione questa richiesta viene abbandonata al primo await, e il job
    // resterebbe "in esecuzione" senza un worker.
    tokio::spawn(async move {
        state.persist_and_publish(&handle).await;
        state.events.publish(Event::JobStatusChanged {
            job_id,
            status: JobStatus::Running,
        });
        run_job(state, handle, only, running).await;
    });

    Ok(())
}

/// Libera il job quando il worker finisce, anche con un panic: senza, il job
/// resterebbe "già in esecuzione" fino al riavvio del servizio.
struct RunningGuard(Arc<JobHandle>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.worker_running.store(false, Ordering::SeqCst);
    }
}

/// Richiede l'interruzione del solo file indicato, lasciando attivo il job.
pub async fn stop_file(state: &SharedState, job_id: Uuid, file_id: Uuid) -> ApiResult<()> {
    let handle = state.handle(job_id).await?;
    {
        let job = handle.job.read().await;
        let file = job
            .file(file_id)
            .ok_or_else(|| ApiError::NotFound(format!("file {file_id} non trovato")))?;
        if file.status != FileStatus::Running {
            return Err(ApiError::Conflict("il file non è in conversione".into()));
        }
    }
    if !handle.request_file_stop(file_id) {
        return Err(ApiError::Conflict("il file non è in conversione".into()));
    }
    Ok(())
}

/// Richiede l'interruzione del job e attende che il worker si fermi.
pub async fn stop_job(state: &SharedState, job_id: Uuid) -> ApiResult<()> {
    let handle = state.handle(job_id).await?;
    handle.request_stop();
    state.wait_worker_stopped(&handle).await;

    // Se il job non era in esecuzione, lo stato va comunque marcato come fermo.
    state
        .mutate(job_id, |job| {
            if job.status == JobStatus::Pending {
                job.status = JobStatus::Stopped;
                job.finished_at = Some(OffsetDateTime::now_utc());
            }
            Ok(())
        })
        .await?;
    Ok(())
}

async fn run_job(
    state: SharedState,
    handle: Arc<JobHandle>,
    only: Option<Uuid>,
    running: RunningGuard,
) {
    let job_id = handle.id;

    let (files, concurrency) = {
        let job = handle.job.read().await;
        let pending: Vec<Uuid> = job
            .files
            .iter()
            .filter(|file| file.status == FileStatus::Pending)
            .filter(|file| only.is_none_or(|id| id == file.id))
            .map(|file| file.id)
            .collect();
        (pending, job.concurrency.max(1))
    };
    tracing::info!(%job_id, files = files.len(), concurrency, "avvio conversione job");

    // `for_each_concurrent` avvia i file nell'ordine dell'elenco del job (per
    // default quello di caricamento, modificabile dal frontend): con
    // concurrency = 1 si ottiene la sequenza richiesta dalle specifiche.
    futures::stream::iter(files)
        .for_each_concurrent(concurrency, |file_id| {
            let state = state.clone();
            let handle = handle.clone();
            async move {
                // I file non ancora iniziati restano in attesa: il job fermato
                // può ripartire da qui senza ricaricarli.
                if handle.is_stop_requested() {
                    return;
                }
                if let Err(error) = convert_file(&state, &handle, file_id).await {
                    let message = format!("{error:#}");
                    tracing::error!(%job_id, %file_id, error = %message, "conversione fallita");
                    fail_file(&state, &handle, file_id, message).await;
                }
            }
        })
        .await;

    finalize_job(&state, &handle, running).await;
}

/// Converte un singolo file: probe, codifica, remux, pubblicazione dell'output.
async fn convert_file(state: &SharedState, handle: &Arc<JobHandle>, file_id: Uuid) -> Result<()> {
    let job_id = handle.id;

    // Il file ha un canale di stop proprio: fermarlo non interrompe gli altri
    // file del job. Va registrato prima dello stato `running`, che nel frontend
    // abilita il pulsante Ferma.
    let (_cancel_guard, mut cancel) = handle.register_file_cancel(file_id);

    let (params, stored_name, original_name, input_path) = {
        let mut job = handle.job.write().await;
        let params = job.params.clone();
        let file = job
            .file_mut(file_id)
            .context("file rimosso durante l'esecuzione del job")?;
        file.status = FileStatus::Running;
        file.started_at = Some(OffsetDateTime::now_utc());
        file.error = None;
        file.progress = Default::default();
        (
            params,
            file.stored_name.clone(),
            file.original_name.clone(),
            file.input_path.clone(),
        )
    };
    state.events.publish(Event::FileStatusChanged {
        job_id,
        file_id,
        status: FileStatus::Running,
        error: None,
    });
    state.persist_and_publish(handle).await;

    log_line(
        state,
        job_id,
        file_id,
        &format!("Avvio conversione: {original_name}"),
    )
    .await;

    if *cancel.borrow() {
        mark_cancelled(state, handle, file_id).await;
        return Ok(());
    }

    let output_dir = state.job_output_dir(job_id);
    tokio::fs::create_dir_all(&output_dir)
        .await
        .context("creazione cartella di output del job")?;
    let output_path = output_dir.join(params.output_name(&stored_name));

    // Come negli script: un output già presente non viene sovrascritto.
    if output_path.exists() && !params.overwrite_effective() {
        let size = tokio::fs::metadata(&output_path)
            .await
            .map(|meta| meta.len())
            .unwrap_or(0);
        log_line(
            state,
            job_id,
            file_id,
            &format!("Saltato (output già presente): {}", output_path.display()),
        )
        .await;
        finish_file(
            state,
            handle,
            file_id,
            FileStatus::Skipped,
            Some(output_path),
            Some(size),
            None,
            None,
            None,
        )
        .await;
        return Ok(());
    }

    let info = probe(&state.config.ffmpeg.ffprobe_bin, &input_path)
        .await
        .context("analisi del sorgente con ffprobe")?;
    log_line(
        state,
        job_id,
        file_id,
        &format!(
            "Sorgente: durata {:.2}s, {} frame stimati, {}",
            info.duration_seconds,
            info.estimated_frames,
            match info.audio_streams {
                0 => "audio assente".to_string(),
                1 => "1 traccia audio".to_string(),
                n => format!("{n} tracce audio"),
            }
        ),
    )
    .await;
    if params.codec == Codec::H264 {
        return convert_h264(
            state,
            handle,
            file_id,
            &params,
            &info,
            &input_path,
            &output_path,
            &mut cancel,
        )
        .await;
    }
    let gop = params.effective_keyint(info.frame_rate);
    log_line(
        state,
        job_id,
        file_id,
        &match fps_plausibile(info.frame_rate) {
            Some(fps) => format!(
                "Keyframe ogni {gop} fotogrammi ({:.1} s a {fps:.3} fps)",
                f64::from(gop) / fps
            ),
            None => format!("Keyframe ogni {gop} fotogrammi (frame rate assente o non plausibile)"),
        },
    )
    .await;
    if let Some(filter) = color_tag_filter(&info) {
        log_line(
            state,
            job_id,
            file_id,
            &format!("Sorgente HD senza tag colore: dichiarato BT.709 ({filter})"),
        )
        .await;
    }

    let temp_dir = state.temp_dir();
    tokio::fs::create_dir_all(&temp_dir)
        .await
        .context("creazione cartella temporanea")?;
    let temp_mkv = temp_dir.join(format!(".av1-{file_id}.mkv"));
    let temp_mp4 = temp_dir.join(format!(".av1-{file_id}.mp4"));
    let passlog = temp_dir.join(format!(".av1-{file_id}"));
    let vmaf_json = temp_dir.join(format!(".av1-{file_id}.vmaf.json"));
    let sonda_mkv = temp_dir.join(format!(".av1-{file_id}.sonda.mkv"));
    let sonda_vmaf_json = temp_dir.join(format!(".av1-{file_id}.sonda.vmaf.json"));
    let guard = TempFiles::new(
        vec![
            temp_mkv.clone(),
            temp_mp4.clone(),
            vmaf_json.clone(),
            sonda_mkv.clone(),
            sonda_vmaf_json.clone(),
        ],
        passlog.clone(),
    );

    let passes = total_passes(params.mode);
    let segmenti = if params.mode == EncodingMode::VmafAnalysis {
        segmenti_da_analizzare(
            info.duration_seconds,
            params.vmaf_segments,
            file_id.as_bytes(),
            params.vmaf_segment_duration_seconds,
        )
    } else {
        Vec::new()
    };
    let crf_candidati = if params.mode == EncodingMode::VmafAnalysis {
        crf_da_testare(params.crf, params.crf_test_steps)
    } else {
        Vec::new()
    };
    let sonde = segmenti.len() as u32 * crf_candidati.len() as u32;
    let passi_totali = passi_totali(&params, sonde);

    let (params_codifica, vmaf_analysis) = if params.mode == EncodingMode::VmafAnalysis {
        let Some((crf_scelto, analisi)) = analizza_file(
            state,
            handle,
            file_id,
            &params,
            &info,
            &input_path,
            &segmenti,
            &crf_candidati,
            &sonda_mkv,
            &sonda_vmaf_json,
            passi_totali,
            &mut cancel,
        )
        .await?
        else {
            return Ok(());
        };
        let mut params_codifica = params.clone();
        params_codifica.crf = crf_scelto;
        (params_codifica, Some(analisi))
    } else {
        (params.clone(), None)
    };

    for pass in 1..=passes {
        let pass_progress = if params.mode == EncodingMode::VmafAnalysis {
            sonde.saturating_mul(2) + u32::from(pass)
        } else {
            u32::from(pass)
        };
        let args = match params_codifica.mode {
            EncodingMode::Crf | EncodingMode::VmafAnalysis => {
                build_crf_args(&params_codifica, &info, &input_path, &temp_mkv)
            }
            EncodingMode::TargetSize => {
                let bitrate = compute_video_bitrate(&params_codifica, &info)?;
                if pass == 1 {
                    log_line(
                        state,
                        job_id,
                        file_id,
                        &format!(
                            "Dimensione target {} MB: bitrate video calcolato {} bit/s",
                            params.target_size_mb.unwrap_or_default(),
                            bitrate
                        ),
                    )
                    .await;
                }
                build_two_pass_args(
                    &params_codifica,
                    &info,
                    &input_path,
                    &temp_mkv,
                    &passlog,
                    bitrate,
                    pass,
                )
            }
        };
        if params.mode == EncodingMode::VmafAnalysis && pass == 1 {
            log_line(
                state,
                job_id,
                file_id,
                &format!(
                    "Codifica finale Analisi VMAF con CRF {}",
                    params_codifica.crf
                ),
            )
            .await;
        }

        let parser = ProgressParser::new(
            info.duration_seconds,
            info.estimated_frames,
            pass_number(pass_progress),
            passi_totali,
        );
        let outcome = run_progress_run(state, handle, file_id, &args, parser, &mut cancel)
            .await
            .with_context(|| format!("codifica AV1 (passaggio {pass}/{passes})"))?;

        if outcome == RunOutcome::Cancelled {
            log_line(
                state,
                job_id,
                file_id,
                "Conversione interrotta su richiesta",
            )
            .await;
            cancel_with_partial(state, handle, file_id, &output_path, &temp_mkv, &temp_mp4).await;
            return Ok(());
        }
    }

    let encoded_size = tokio::fs::metadata(&temp_mkv)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    if encoded_size == 0 {
        anyhow::bail!("la codifica ha prodotto un file vuoto");
    }

    log_line(state, job_id, file_id, "Remux in MP4 (tag av01, faststart)").await;
    let remux_args = build_remux_args(&temp_mkv, &temp_mp4);
    let outcome = run_ffmpeg(
        &state.config.ffmpeg.ffmpeg_bin,
        &remux_args,
        None,
        &mut cancel,
        |event| {
            if let FfmpegEvent::Log(line) = event {
                tracing::debug!(%job_id, %file_id, "ffmpeg remux: {line}");
            }
        },
    )
    .await
    .context("remux del file MP4 finale")?;

    if outcome == RunOutcome::Cancelled {
        cancel_with_partial(state, handle, file_id, &output_path, &temp_mkv, &temp_mp4).await;
        return Ok(());
    }

    // Rinomina finale: l'output definitivo compare solo quando è completo.
    move_file_on_disk(&temp_mp4, &output_path)
        .await
        .context("spostamento del file convertito nella cartella di output")?;
    let final_size = tokio::fs::metadata(&output_path)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);

    let vmaf = if params.measure_vmaf {
        let measurement = measure_vmaf(
            state,
            handle,
            file_id,
            &params_codifica,
            &info,
            &input_path,
            &output_path,
            &vmaf_json,
            passi_totali,
            &mut cancel,
        )
        .await;
        Some(measurement)
    } else {
        None
    };

    log_line(
        state,
        job_id,
        file_id,
        &format!(
            "Completato: {} — dimensione finale {}",
            output_path.display(),
            format_size(final_size)
        ),
    )
    .await;
    drop(guard);

    finish_file(
        state,
        handle,
        file_id,
        FileStatus::Completed,
        Some(output_path),
        Some(final_size),
        None,
        vmaf,
        vmaf_analysis,
    )
    .await;
    Ok(())
}

/// Sezione H264: la conversione di `convert_h264.sh` (libx264 + audio, un solo
/// passaggio), scritta in un file temporaneo e pubblicata con una rinomina
/// come la catena AV1, così l'output definitivo compare solo completo.
#[allow(clippy::too_many_arguments)]
async fn convert_h264(
    state: &SharedState,
    handle: &Arc<JobHandle>,
    file_id: Uuid,
    params: &EncodingParams,
    info: &MediaInfo,
    input_path: &Path,
    output_path: &Path,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<()> {
    let job_id = handle.id;
    let h264 = &params.h264;

    let temp_dir = state.temp_dir();
    tokio::fs::create_dir_all(&temp_dir)
        .await
        .context("creazione cartella temporanea")?;
    let temp_output = temp_dir.join(format!(".h264-{file_id}.{}", h264.container.extension()));
    let guard = TempFiles::new(
        vec![temp_output.clone()],
        temp_dir.join(format!(".h264-{file_id}")),
    );

    if let Some(filter) = h264_scale_filter(h264, info) {
        let line = if h264.scale.is_empty() {
            format!(
                "downscale: {}x{} -> {}p (larghezza auto, AR invariato)",
                info.width.unwrap_or(0),
                info.height.unwrap_or(0),
                h264.auto_height
            )
        } else {
            format!("scala manuale: {filter}")
        };
        log_line(state, job_id, file_id, &line).await;
    }
    if !info.has_audio() {
        log_line(state, job_id, file_id, "ATTENZIONE: nessuna traccia audio").await;
    }
    let input_size = tokio::fs::metadata(input_path)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    log_line(
        state,
        job_id,
        file_id,
        &format!(
            "IN : {}  ({}, {:.1}s)",
            input_path.display(),
            format_size(input_size),
            info.duration_seconds
        ),
    )
    .await;
    log_line(
        state,
        job_id,
        file_id,
        &format!("OUT: {}", output_path.display()),
    )
    .await;
    log_line(
        state,
        job_id,
        file_id,
        &format!(
            "CFG: crf={} preset={} g={} aq={}:{} dn='{}' audio={}@{}",
            h264.crf,
            h264.preset,
            h264.gop,
            h264.aq_mode,
            h264.aq_strength,
            h264.denoise,
            h264.audio_codec,
            h264.audio_bitrate
        ),
    )
    .await;

    let started = std::time::Instant::now();
    let args = build_h264_args(
        h264,
        params.progress_interval,
        info,
        input_path,
        &temp_output,
    );
    let parser = ProgressParser::new(info.duration_seconds, info.estimated_frames, 1, 1);
    let outcome = run_progress_run(state, handle, file_id, &args, parser, cancel)
        .await
        .context("codifica H.264")?;
    if outcome == RunOutcome::Cancelled {
        log_line(
            state,
            job_id,
            file_id,
            "Conversione interrotta su richiesta",
        )
        .await;
        cancel_with_partial(
            state,
            handle,
            file_id,
            output_path,
            &temp_output,
            &temp_output,
        )
        .await;
        return Ok(());
    }

    let encoded_size = tokio::fs::metadata(&temp_output)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    if encoded_size == 0 {
        anyhow::bail!("la codifica ha prodotto un file vuoto");
    }
    move_file_on_disk(&temp_output, output_path)
        .await
        .context("spostamento del file convertito nella cartella di output")?;
    let final_size = tokio::fs::metadata(output_path)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);

    let seconds = started.elapsed().as_secs();
    log_line(
        state,
        job_id,
        file_id,
        &format!(
            "size: {} -> {}  ({}, {})  in {}m{}s",
            format_size(input_size),
            format_size(final_size),
            variazione_percentuale(input_size, final_size),
            variazione_mb(input_size, final_size),
            seconds / 60,
            seconds % 60
        ),
    )
    .await;
    log_line(
        state,
        job_id,
        file_id,
        &format!("fatto: {}", output_path.display()),
    )
    .await;
    drop(guard);

    finish_file(
        state,
        handle,
        file_id,
        FileStatus::Completed,
        Some(output_path.to_path_buf()),
        Some(final_size),
        None,
        None,
        None,
    )
    .await;
    Ok(())
}

/// Variazione di dimensione come la stampa lo script: `%+.1f%%`.
fn variazione_percentuale(prima: u64, dopo: u64) -> String {
    if prima == 0 {
        return "N/D".to_string();
    }
    format!("{:+.1}%", (dopo as f64 / prima as f64 - 1.0) * 100.0)
}

/// Variazione in MiB, come `(b-a)/1048576` dello script.
fn variazione_mb(prima: u64, dopo: u64) -> String {
    format!("{:+.1} MB", (dopo as f64 - prima as f64) / 1_048_576.0)
}

fn nota_modello_hfr(effettivo: &str, configurato: &str) -> String {
    format!("Sorgente ad alto frame rate: modello VMAF {effettivo} al posto di {configurato}")
}

// Il contesto comprende sorgente, output, temporanei e canale di cancellazione
// perché la misura deve restare un passaggio isolato e tollerante agli errori.
#[allow(clippy::too_many_arguments)]
async fn measure_vmaf(
    state: &SharedState,
    handle: &Arc<JobHandle>,
    file_id: Uuid,
    params: &crate::config::EncodingParams,
    source_info: &crate::ffmpeg::probe::MediaInfo,
    input_path: &Path,
    output_path: &Path,
    log_json: &Path,
    total_passes: u8,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> VmafMeasurement {
    let started = std::time::Instant::now();
    let model = modello_vmaf_effettivo(&params.vmaf_model, source_info.frame_rate);
    let error_measurement = |error: String, duration_seconds: f64| VmafMeasurement {
        model: model.clone(),
        duration_seconds,
        error: Some(error),
        ..Default::default()
    };

    log_line(
        state,
        handle.id,
        file_id,
        "Misura VMAF dell'output rispetto al sorgente",
    )
    .await;
    if model != params.vmaf_model {
        log_line(
            state,
            handle.id,
            file_id,
            &nota_modello_hfr(&model, &params.vmaf_model),
        )
        .await;
    }

    let output_info = match probe(&state.config.ffmpeg.ffprobe_bin, output_path).await {
        Ok(info) => info,
        Err(error) => {
            let message = format!("probe dell'output per VMAF fallito: {error:#}");
            log_line(
                state,
                handle.id,
                file_id,
                &format!("VMAF fallito: {message}"),
            )
            .await;
            return error_measurement(message, started.elapsed().as_secs_f64());
        }
    };

    let tag_colore = color_tag_filter(source_info);
    let scale_to = match (
        output_info.width,
        output_info.height,
        source_info.width,
        source_info.height,
    ) {
        (Some(output_width), Some(output_height), Some(source_width), Some(source_height))
            if (output_width, output_height) != (source_width, source_height) =>
        {
            Some((output_width, output_height))
        }
        (Some(_), Some(_), Some(_), Some(_)) => None,
        _ => {
            log_line(
                state,
                handle.id,
                file_id,
                "Dimensioni VMAF non complete: confronto senza riscalatura",
            )
            .await;
            None
        }
    };
    let request = VmafRequest {
        distorted: output_path,
        reference: input_path,
        log_json,
        model: &model,
        pixel_format: &params.pixel_format,
        threads: params.cpus,
        riferimento_inizio: None,
        riferimento_durata: None,
        scale_to,
        tag_colore: tag_colore.as_deref(),
        progress_interval: params.progress_interval,
    };
    let args = build_vmaf_args(&request);
    let parser = ProgressParser::new(
        source_info.duration_seconds,
        source_info.estimated_frames,
        total_passes,
        total_passes,
    );
    let outcome = match run_progress_run(state, handle, file_id, &args, parser, cancel).await {
        Ok(outcome) => outcome,
        Err(error) => {
            let message = format!("esecuzione VMAF fallita: {error:#}");
            log_line(
                state,
                handle.id,
                file_id,
                &format!("VMAF fallito: {message}"),
            )
            .await;
            return error_measurement(message, started.elapsed().as_secs_f64());
        }
    };

    if outcome == RunOutcome::Cancelled {
        let message = "misura interrotta".to_string();
        log_line(state, handle.id, file_id, "VMAF interrotto").await;
        return error_measurement(message, started.elapsed().as_secs_f64());
    }

    let contenuto = match tokio::fs::read_to_string(log_json).await {
        Ok(contenuto) => contenuto,
        Err(error) => {
            let message = format!("lettura del log VMAF fallita: {error}");
            log_line(
                state,
                handle.id,
                file_id,
                &format!("VMAF fallito: {message}"),
            )
            .await;
            return error_measurement(message, started.elapsed().as_secs_f64());
        }
    };
    let scores = match parse_vmaf_log(&contenuto) {
        Ok(scores) => scores,
        Err(error) => {
            let message = format!("parsing del log VMAF fallito: {error:#}");
            log_line(
                state,
                handle.id,
                file_id,
                &format!("VMAF fallito: {message}"),
            )
            .await;
            return error_measurement(message, started.elapsed().as_secs_f64());
        }
    };
    let duration_seconds = started.elapsed().as_secs_f64();
    let Some(score) = scores.mean else {
        let message = "log VMAF senza punteggio medio".to_string();
        log_line(
            state,
            handle.id,
            file_id,
            &format!("VMAF fallito: {message}"),
        )
        .await;
        return error_measurement(message, duration_seconds);
    };
    log_line(
        state,
        handle.id,
        file_id,
        &format!("VMAF {score:.2} (modello {model})"),
    )
    .await;
    VmafMeasurement {
        score: Some(score),
        min: scores.min,
        harmonic_mean: scores.harmonic_mean,
        model,
        duration_seconds,
        error: None,
    }
}

fn passi_totali(params: &EncodingParams, sonde: u32) -> u8 {
    u8::try_from(
        sonde.saturating_mul(2)
            + u32::from(total_passes(params.mode))
            + u32::from(params.measure_vmaf),
    )
    .unwrap_or(u8::MAX)
}

fn pass_number(pass: u32) -> u8 {
    pass.min(u8::MAX as u32) as u8
}

#[allow(clippy::too_many_arguments)]
async fn analizza_file(
    state: &SharedState,
    handle: &Arc<JobHandle>,
    file_id: Uuid,
    params: &EncodingParams,
    info: &crate::ffmpeg::probe::MediaInfo,
    input_path: &Path,
    segmenti: &[crate::ffmpeg::vmaf::SegmentoAnalisi],
    crf_candidati: &[u8],
    sonda_mkv: &Path,
    sonda_vmaf_json: &Path,
    passi_totali: u8,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<Option<(u8, VmafAnalysis)>> {
    let started = std::time::Instant::now();
    let job_id = handle.id;
    let segmenti_persistiti = segmenti
        .iter()
        .map(|segmento| SegmentoAnalisiPersistito {
            indice: segmento.indice,
            inizio_secondi: segmento.inizio_secondi,
            durata_secondi: segmento.durata_secondi,
        })
        .collect::<Vec<_>>();
    let modello = modello_vmaf_effettivo(&params.vmaf_model, info.frame_rate);
    if modello != params.vmaf_model {
        log_line(
            state,
            job_id,
            file_id,
            &nota_modello_hfr(&modello, &params.vmaf_model),
        )
        .await;
    }
    log_line(
        state,
        job_id,
        file_id,
        &format!(
            "Analisi VMAF: {} segmenti ({}) — CRF da provare {:?}, target {:.2}, modello {}",
            segmenti.len(),
            segmenti
                .iter()
                .map(|segmento| format!("{}s", format_clock(segmento.inizio_secondi)))
                .collect::<Vec<_>>()
                .join(", "),
            crf_candidati,
            params.vmaf_target,
            modello
        ),
    )
    .await;
    if segmenti.len() < params.vmaf_segments as usize {
        log_line(
            state,
            job_id,
            file_id,
            &format!(
                "Analisi VMAF: durata insufficiente: ridotti a {} segmenti",
                segmenti.len()
            ),
        )
        .await;
    }
    if crf_candidati.is_empty() {
        log_line(
            state,
            job_id,
            file_id,
            "Analisi VMAF: nessun CRF candidato entro il limite 63",
        )
        .await;
    }

    let tag_colore = color_tag_filter(info);
    let mut risultati = Vec::with_capacity(crf_candidati.len());
    let mut passo = 0u32;
    for &crf in crf_candidati {
        let mut vmaf_per_segmento = Vec::with_capacity(segmenti.len());
        let mut bitrate_per_segmento = Vec::with_capacity(segmenti.len());
        for (indice, segmento) in segmenti.iter().enumerate() {
            if handle.is_stop_requested() {
                mark_cancelled(state, handle, file_id).await;
                return Ok(None);
            }
            passo += 1;
            let probe_request = SondaRequest {
                params,
                info,
                input: input_path,
                output_mkv: sonda_mkv,
                segmento,
                crf,
            };
            let probe_args = build_probe_args(&probe_request);
            let probe_parser =
                ProgressParser::new(segmento.durata_secondi, 0, pass_number(passo), passi_totali);
            let probe_outcome = match run_progress_run(
                state,
                handle,
                file_id,
                &probe_args,
                probe_parser,
                cancel,
            )
            .await
            {
                Ok(outcome) => outcome,
                Err(error) => {
                    log_line(
                        state,
                        job_id,
                        file_id,
                        &format!(
                            "Analisi VMAF - CRF {}, segmento {}/{}: codifica sonda fallita: {error:#}",
                            crf,
                            indice + 1,
                            segmenti.len()
                        ),
                    )
                    .await;
                    vmaf_per_segmento.push(None);
                    bitrate_per_segmento.push(None);
                    continue;
                }
            };
            if probe_outcome == RunOutcome::Cancelled {
                mark_cancelled(state, handle, file_id).await;
                return Ok(None);
            }
            let bitrate = tokio::fs::metadata(sonda_mkv)
                .await
                .map(|metadata| (metadata.len() as f64 * 8.0 / segmento.durata_secondi) as u64)
                .ok();
            passo += 1;
            let sonda_info = match probe(&state.config.ffmpeg.ffprobe_bin, sonda_mkv).await {
                Ok(info) => info,
                Err(error) => {
                    log_line(
                        state,
                        job_id,
                        file_id,
                        &format!(
                            "Analisi VMAF - CRF {}, segmento {}/{}: probe sonda fallito: {error:#}",
                            crf,
                            indice + 1,
                            segmenti.len()
                        ),
                    )
                    .await;
                    vmaf_per_segmento.push(None);
                    bitrate_per_segmento.push(bitrate);
                    continue;
                }
            };
            let scale_to = match (sonda_info.width, sonda_info.height, info.width, info.height) {
                (Some(width), Some(height), Some(source_width), Some(source_height))
                    if (width, height) != (source_width, source_height) =>
                {
                    Some((width, height))
                }
                _ => None,
            };
            let request = VmafRequest {
                distorted: sonda_mkv,
                reference: input_path,
                log_json: sonda_vmaf_json,
                model: &modello,
                pixel_format: &params.pixel_format,
                threads: params.cpus,
                riferimento_inizio: Some(segmento.inizio_secondi),
                riferimento_durata: Some(segmento.durata_secondi),
                scale_to,
                tag_colore: tag_colore.as_deref(),
                progress_interval: params.progress_interval,
            };
            let vmaf_args = build_vmaf_args(&request);
            let vmaf_parser =
                ProgressParser::new(segmento.durata_secondi, 0, pass_number(passo), passi_totali);
            remove_file_if_present(sonda_vmaf_json).await;
            let vmaf_outcome =
                match run_progress_run(state, handle, file_id, &vmaf_args, vmaf_parser, cancel)
                    .await
                {
                    Ok(outcome) => outcome,
                    Err(error) => {
                        log_line(
                            state,
                            job_id,
                            file_id,
                            &format!(
                                "Analisi VMAF - CRF {}, segmento {}/{}: misura fallita: {error:#}",
                                crf,
                                indice + 1,
                                segmenti.len()
                            ),
                        )
                        .await;
                        vmaf_per_segmento.push(None);
                        bitrate_per_segmento.push(bitrate);
                        continue;
                    }
                };
            if vmaf_outcome == RunOutcome::Cancelled {
                mark_cancelled(state, handle, file_id).await;
                return Ok(None);
            }
            let score = match tokio::fs::read_to_string(sonda_vmaf_json).await {
                Ok(contenuto) => match parse_vmaf_log(&contenuto) {
                    Ok(scores) => scores.mean,
                    Err(error) => {
                        log_line(
                            state,
                            job_id,
                            file_id,
                            &format!(
                                "Analisi VMAF - CRF {}, segmento {}/{}: parsing fallito: {error:#}",
                                crf,
                                indice + 1,
                                segmenti.len()
                            ),
                        )
                        .await;
                        None
                    }
                },
                Err(error) => {
                    log_line(
                        state,
                        job_id,
                        file_id,
                        &format!(
                            "Analisi VMAF - CRF {}, segmento {}/{}: log VMAF assente: {error}",
                            crf,
                            indice + 1,
                            segmenti.len()
                        ),
                    )
                    .await;
                    None
                }
            };
            if score.is_none() {
                log_line(
                    state,
                    job_id,
                    file_id,
                    &format!(
                        "Analisi VMAF - CRF {}, segmento {}/{}: sonda fallita o misura non valida",
                        crf,
                        indice + 1,
                        segmenti.len()
                    ),
                )
                .await;
            } else {
                log_line(
                    state,
                    job_id,
                    file_id,
                    &format!(
                        "Analisi VMAF - CRF {}, segmento {}/{} (da {}): VMAF {:.2}, {:.2} Mb/s",
                        crf,
                        indice + 1,
                        segmenti.len(),
                        format_clock(segmento.inizio_secondi),
                        score.unwrap_or_default(),
                        bitrate.unwrap_or_default() as f64 / 1_000_000.0
                    ),
                )
                .await;
            }
            vmaf_per_segmento.push(score);
            bitrate_per_segmento.push(bitrate);
        }
        let valori = vmaf_per_segmento
            .iter()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        let bitrate_valori = bitrate_per_segmento
            .iter()
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        risultati.push(RisultatoCrf {
            crf,
            vmaf_medio: (!valori.is_empty())
                .then(|| valori.iter().sum::<f64>() / valori.len() as f64),
            bitrate_medio_bps: (!bitrate_valori.is_empty())
                .then(|| bitrate_valori.iter().sum::<u64>() / bitrate_valori.len() as u64),
            vmaf_per_segmento,
        });
    }

    let (crf_scelto, motivo) = scegli_crf(&risultati, params.vmaf_target, params.crf);
    let analisi = VmafAnalysis {
        crf_scelto,
        crf_di_partenza: params.crf,
        target: params.vmaf_target,
        modello: modello.clone(),
        motivo,
        segmenti: segmenti_persistiti,
        risultati,
        duration_seconds: started.elapsed().as_secs_f64(),
        error: (motivo == crate::models::MotivoScelta::AnalisiNonEseguibile)
            .then(|| "nessuna sonda ha prodotto una misura VMAF valida".to_string()),
    };
    for riga in righe_riepilogo(&analisi) {
        log_line(state, job_id, file_id, &riga).await;
    }
    Ok(Some((crf_scelto, analisi)))
}

/// Esegue un passaggio ffmpeg propagando progresso e log verso il frontend.
async fn run_progress_run(
    state: &SharedState,
    handle: &Arc<JobHandle>,
    file_id: Uuid,
    args: &[std::ffi::OsString],
    parser: ProgressParser,
    cancel: &mut tokio::sync::watch::Receiver<bool>,
) -> Result<RunOutcome> {
    let job_id = handle.id;
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<FfmpegEvent>();

    // Gli eventi ffmpeg arrivano da un callback sincrono: passano su un canale
    // per poter essere gestiti con codice asincrono (log su file, broadcast).
    let pump = {
        let state = state.clone();
        let handle = handle.clone();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    FfmpegEvent::Progress(progress) => {
                        let line = format_progress_line("Codifica", &progress);
                        let overall = {
                            let mut job = handle.job.write().await;
                            if let Some(file) = job.file_mut(file_id) {
                                file.progress = progress.clone();
                            }
                            job.overall_progress()
                        };
                        log_line(&state, job_id, file_id, &line).await;
                        state.events.publish(Event::FileProgress {
                            job_id,
                            file_id,
                            progress,
                            overall_progress: overall,
                        });
                    }
                    FfmpegEvent::Log(line) => {
                        // SVT-AV1 scrive anche il proprio banner su stderr: resta
                        // nel log di conversione, ma non va segnalato come problema.
                        if is_ffmpeg_error_line(&line) {
                            tracing::warn!(%job_id, %file_id, "ffmpeg: {line}");
                        } else {
                            tracing::debug!(%job_id, %file_id, "ffmpeg: {line}");
                        }
                        log_line(&state, job_id, file_id, &format!("ffmpeg: {line}")).await;
                    }
                }
            }
        })
    };

    let outcome = run_ffmpeg(
        &state.config.ffmpeg.ffmpeg_bin,
        args,
        Some(parser),
        cancel,
        move |event| {
            let _ = tx.send(event);
        },
    )
    .await;

    // Il canale si chiude con il callback: attendere il pump garantisce che
    // tutte le righe siano state scritte prima di cambiare stato al file.
    let _ = pump.await;
    outcome
}

/// Distingue una riga di stderr che segnala un problema dalla diagnostica
/// informativa (il banner di SVT-AV1, per esempio).
fn is_ffmpeg_error_line(line: &str) -> bool {
    let lower = line.to_ascii_lowercase();
    if lower.contains("[info]") {
        return false;
    }
    ["error", "failed", "invalid", "unable", "cannot", "no such"]
        .iter()
        .any(|marker| lower.contains(marker))
}

#[allow(clippy::too_many_arguments)]
async fn finish_file(
    state: &SharedState,
    handle: &Arc<JobHandle>,
    file_id: Uuid,
    status: FileStatus,
    output_path: Option<PathBuf>,
    output_size: Option<u64>,
    error: Option<String>,
    vmaf: Option<VmafMeasurement>,
    vmaf_analysis: Option<VmafAnalysis>,
) {
    {
        let mut job = handle.job.write().await;
        if let Some(file) = job.file_mut(file_id) {
            file.status = status;
            file.finished_at = Some(OffsetDateTime::now_utc());
            file.output_path = output_path;
            file.output_size_bytes = output_size;
            file.error = error.clone();
            file.vmaf = vmaf;
            file.vmaf_analysis = vmaf_analysis;
            if status == FileStatus::Completed || status == FileStatus::Skipped {
                file.progress.percent = 100.0;
            }
        }
    }
    state.events.publish(Event::FileStatusChanged {
        job_id: handle.id,
        file_id,
        status,
        error,
    });
    state.persist_and_publish(handle).await;
}

async fn mark_cancelled(state: &SharedState, handle: &Arc<JobHandle>, file_id: Uuid) {
    finish_file(
        state,
        handle,
        file_id,
        FileStatus::Cancelled,
        None,
        None,
        None,
        None,
        None,
    )
    .await;
}

/// Chiude un file interrotto conservando l'eventuale output parziale nella
/// cartella del job, così resta scaricabile. Preferisce il Matroska completo
/// della codifica al MP4 del remux, che può essere troncato prima del `moov`.
async fn cancel_with_partial(
    state: &SharedState,
    handle: &Arc<JobHandle>,
    file_id: Uuid,
    output_path: &Path,
    temp_mkv: &Path,
    temp_mp4: &Path,
) {
    let preserved = preserve_partial(output_path, temp_mkv, temp_mp4).await;
    if let Some((path, size)) = &preserved {
        log_line(
            state,
            handle.id,
            file_id,
            &format!(
                "File parziale disponibile: {} — {}",
                path.display(),
                format_size(*size)
            ),
        )
        .await;
    }
    finish_file(
        state,
        handle,
        file_id,
        FileStatus::Cancelled,
        preserved.as_ref().map(|(path, _)| path.clone()),
        preserved.as_ref().map(|(_, size)| *size),
        None,
        None,
        None,
    )
    .await;
}

/// Sposta nella cartella di output il primo file non vuoto fra output finale,
/// Matroska della codifica e MP4 del remux. Il nome prende il suffisso
/// `_parziale` per non confonderlo con un output completo.
async fn preserve_partial(
    output_path: &Path,
    temp_mkv: &Path,
    temp_mp4: &Path,
) -> Option<(PathBuf, u64)> {
    for candidate in [output_path, temp_mkv, temp_mp4] {
        let Ok(metadata) = tokio::fs::metadata(candidate).await else {
            continue;
        };
        if metadata.len() == 0 {
            continue;
        }
        if candidate == output_path {
            return Some((candidate.to_path_buf(), metadata.len()));
        }
        let extension = candidate
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or("mkv");
        let stem = output_path
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("output");
        let partial = output_path
            .parent()
            .map(|dir| dir.join(format!("{stem}_parziale.{extension}")))?;
        match move_file_on_disk(candidate, &partial).await {
            Ok(()) => {
                let size = tokio::fs::metadata(&partial)
                    .await
                    .map(|meta| meta.len())
                    .unwrap_or(metadata.len());
                return Some((partial, size));
            }
            Err(error) => {
                tracing::warn!(
                    path = %candidate.display(),
                    %error,
                    "conservazione del file parziale fallita"
                );
            }
        }
    }
    None
}

async fn fail_file(state: &SharedState, handle: &Arc<JobHandle>, file_id: Uuid, message: String) {
    log_line(state, handle.id, file_id, &format!("ERRORE: {message}")).await;
    let file_name = {
        let job = handle.job.read().await;
        job.file(file_id)
            .map(|file| file.original_name.clone())
            .unwrap_or_default()
    };
    finish_file(
        state,
        handle,
        file_id,
        FileStatus::Failed,
        None,
        None,
        Some(message.clone()),
        None,
        None,
    )
    .await;

    let job = handle.job.read().await.clone();
    state
        .slack
        .notify_file_failed(&job, &file_name, &message)
        .await;
}

/// Stato del job al termine del worker. Con file ancora in attesa (avvio di un
/// singolo file) il job non è finito, nemmeno se quel file è fallito.
fn final_status(counts: &JobCounts, stop_requested: bool) -> JobStatus {
    if stop_requested && counts.pending + counts.cancelled > 0 {
        JobStatus::Stopped
    } else if counts.pending > 0 {
        JobStatus::Pending
    } else if counts.failed > 0 {
        JobStatus::Failed
    } else {
        JobStatus::Completed
    }
}

/// Calcola lo stato finale del job e invia la notifica Slack di chiusura.
async fn finalize_job(state: &SharedState, handle: &Arc<JobHandle>, running: RunningGuard) {
    let job = {
        let mut job = handle.job.write().await;
        job.status = final_status(&job.counts(), handle.is_stop_requested());
        job.finished_at = job.status.is_terminal().then(OffsetDateTime::now_utc);
        // Liberato insieme allo stato finale: chi riavvia il job appena lo vede
        // fermo non deve ricevere "già in esecuzione" mentre qui si salva o si
        // attende la risposta di Slack.
        drop(running);
        job.clone()
    };

    tracing::info!(
        job_id = %job.id,
        status = ?job.status,
        completati = job.counts().completed,
        falliti = job.counts().failed,
        "job terminato"
    );
    state.persist_and_publish(handle).await;
    state.events.publish(Event::JobStatusChanged {
        job_id: job.id,
        status: job.status,
    });
    if job.status.is_terminal() {
        state.slack.notify_job_finished(&job).await;
    }
}

async fn log_line(state: &SharedState, job_id: Uuid, file_id: Uuid, line: &str) {
    let entry = state.logs.append(job_id, file_id, line).await;
    state.events.publish(Event::FileLog {
        job_id,
        file_id,
        line: entry,
    });
}

/// Rimuove i file temporanei della conversione, anche in caso di errore.
struct TempFiles {
    paths: Vec<PathBuf>,
    passlog_prefix: PathBuf,
}

impl TempFiles {
    fn new(paths: Vec<PathBuf>, passlog_prefix: PathBuf) -> Self {
        Self {
            paths,
            passlog_prefix,
        }
    }
}

impl Drop for TempFiles {
    fn drop(&mut self) {
        let mut paths = std::mem::take(&mut self.paths);
        // ffmpeg genera i log del two-pass aggiungendo un suffisso al prefisso.
        for suffix in ["-0.log", "-0.log.mbtree"] {
            paths.push(PathBuf::from(format!(
                "{}{suffix}",
                self.passlog_prefix.display()
            )));
        }
        tokio::spawn(async move {
            for path in paths {
                remove_file_if_present_quiet(&path).await;
            }
        });
    }
}

async fn remove_file_if_present_quiet(path: &Path) {
    if tokio::fs::metadata(path).await.is_ok() {
        remove_file_if_present(path).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Config, EncodingParams};
    use crate::ffmpeg::encode::total_passes_with_measure;
    use crate::state::AppState;

    async fn state_di_prova(dir: &Path) -> SharedState {
        let mut config = Config::default();
        config.paths.input_dir = dir.join("in");
        config.paths.output_dir = dir.join("out");
        config.paths.data_dir = dir.join("data");
        config.paths.log_dir = dir.join("logs");
        config.prepare_directories().unwrap();
        AppState::new(config).await.unwrap()
    }

    #[tokio::test]
    async fn un_job_senza_file_non_parte() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_di_prova(dir.path()).await;
        let view = state
            .create_job("vuoto".into(), EncodingParams::default(), 1)
            .await
            .unwrap();
        let error = start_job(state.clone(), view.job.id).await.unwrap_err();
        assert!(matches!(error, ApiError::BadRequest(_)));
    }

    #[tokio::test]
    async fn stop_su_job_fermo_lo_marca_interrotto() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_di_prova(dir.path()).await;
        let view = state
            .create_job("fermo".into(), EncodingParams::default(), 1)
            .await
            .unwrap();
        stop_job(&state, view.job.id).await.unwrap();
        assert_eq!(
            state.view(view.job.id).await.unwrap().job.status,
            JobStatus::Stopped
        );
    }

    #[tokio::test]
    async fn start_di_un_file_gia_elaborato_e_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_di_prova(dir.path()).await;
        let job_id = state
            .create_job("file gia elaborato".into(), EncodingParams::default(), 1)
            .await
            .unwrap()
            .job
            .id;
        let file_id = Uuid::new_v4();
        state
            .mutate(job_id, |job| {
                let mut file = crate::models::JobFile::new(
                    "a.mp4".into(),
                    "a.mp4".into(),
                    dir.path().join("a.mp4"),
                    1,
                );
                file.id = file_id;
                file.status = FileStatus::Completed;
                job.files.push(file);
                Ok(())
            })
            .await
            .unwrap();
        let error = start_file(state.clone(), job_id, file_id)
            .await
            .unwrap_err();
        assert!(matches!(error, ApiError::Conflict(_)));
        let error = start_file(state.clone(), job_id, Uuid::new_v4())
            .await
            .unwrap_err();
        assert!(matches!(error, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn stop_di_un_file_senza_conversione_e_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_di_prova(dir.path()).await;
        let view = state
            .create_job("file fermo".into(), EncodingParams::default(), 1)
            .await
            .unwrap();
        let job_id = view.job.id;
        let file_id = Uuid::new_v4();
        state
            .mutate(job_id, |job| {
                let mut file = crate::models::JobFile::new(
                    "a.mp4".into(),
                    "a.mp4".into(),
                    dir.path().join("a.mp4"),
                    1,
                );
                file.id = file_id;
                job.files.push(file);
                Ok(())
            })
            .await
            .unwrap();
        let error = stop_file(&state, job_id, file_id).await.unwrap_err();
        assert!(matches!(error, ApiError::Conflict(_)));
    }

    #[tokio::test]
    async fn il_file_interrotto_conserva_il_matroska_parziale() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        tokio::fs::create_dir_all(&out).await.unwrap();
        let output = out.join("film_av1.mp4");
        let temp_mkv = dir.path().join(".av1-x.mkv");
        let temp_mp4 = dir.path().join(".av1-x.mp4");
        tokio::fs::write(&temp_mkv, b"matroska").await.unwrap();

        let (path, size) = preserve_partial(&output, &temp_mkv, &temp_mp4)
            .await
            .unwrap();
        assert_eq!(path, out.join("film_av1_parziale.mkv"));
        assert_eq!(size, 8);
        assert!(!temp_mkv.exists());
    }

    #[tokio::test]
    async fn un_output_gia_pubblicato_resta_al_suo_posto() {
        let dir = tempfile::tempdir().unwrap();
        let output = dir.path().join("film_av1.mp4");
        tokio::fs::write(&output, b"mp4").await.unwrap();
        let (path, size) = preserve_partial(
            &output,
            &dir.path().join("mancante.mkv"),
            &dir.path().join("mancante.mp4"),
        )
        .await
        .unwrap();
        assert_eq!(path, output);
        assert_eq!(size, 3);
    }

    #[test]
    fn le_righe_informative_di_ffmpeg_non_sono_errori() {
        assert!(!is_ffmpeg_error_line(
            "Svt[info]: SVT [version]:\tSVT-AV1 Encoder Lib v4.2.0"
        ));
        assert!(!is_ffmpeg_error_line("Svt[info]: -------------------"));
        assert!(is_ffmpeg_error_line(
            "Svt[error]: Instance 1: Invalid tune flag"
        ));
        assert!(is_ffmpeg_error_line(
            "Error opening output file /tmp/a.mkv."
        ));
        assert!(is_ffmpeg_error_line("prova.mp4: No such file or directory"));
    }

    #[test]
    fn un_job_senza_misura_non_cambia_i_passaggi() {
        assert_eq!(
            total_passes_with_measure(EncodingMode::Crf, false),
            total_passes(EncodingMode::Crf)
        );
        assert_eq!(
            total_passes_with_measure(EncodingMode::TargetSize, false),
            total_passes(EncodingMode::TargetSize)
        );
    }

    #[test]
    fn il_conteggio_dei_passaggi_satura() {
        let params = EncodingParams {
            mode: EncodingMode::VmafAnalysis,
            ..Default::default()
        };
        assert_eq!(passi_totali(&params, 100), 201);
        assert_eq!(passi_totali(&params, 1_000), 255);
    }

    #[test]
    fn senza_modalita_di_analisi_non_ci_sono_sonde() {
        let params = EncodingParams::default();
        assert_eq!(passi_totali(&params, 0), 1);
        let params = EncodingParams {
            measure_vmaf: true,
            ..Default::default()
        };
        assert_eq!(passi_totali(&params, 0), 2);
    }

    #[tokio::test]
    async fn avviare_un_job_inesistente_e_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_di_prova(dir.path()).await;
        let error = start_job(state.clone(), Uuid::new_v4()).await.unwrap_err();
        assert!(matches!(error, ApiError::NotFound(_)));
    }

    #[tokio::test]
    async fn l_avvio_lascia_il_job_gia_in_esecuzione() {
        let dir = tempfile::tempdir().unwrap();
        let state = state_di_prova(dir.path()).await;
        let view = state
            .create_job("avvio".into(), EncodingParams::default(), 1)
            .await
            .unwrap();
        let job_id = view.job.id;
        state
            .mutate(job_id, |job| {
                job.files.push(crate::models::JobFile::new(
                    "a.mp4".into(),
                    "a.mp4".into(),
                    dir.path().join("a.mp4"),
                    1,
                ));
                Ok(())
            })
            .await
            .unwrap();

        start_job(state.clone(), job_id).await.unwrap();
        // La risposta di `start` deve poter abilitare subito il pulsante Ferma:
        // il job non può restare `pending` dopo l'avvio.
        assert_ne!(
            state.view(job_id).await.unwrap().job.status,
            JobStatus::Pending
        );
    }

    #[test]
    fn lo_stato_finale_tiene_conto_dei_file_in_attesa() {
        let counts = |pending, completed, failed, cancelled| JobCounts {
            pending,
            completed,
            failed,
            cancelled,
            ..Default::default()
        };
        assert_eq!(
            final_status(&counts(0, 2, 0, 0), false),
            JobStatus::Completed
        );
        assert_eq!(final_status(&counts(0, 1, 1, 0), false), JobStatus::Failed);
        // Un file avviato da solo e fallito non chiude il job.
        assert_eq!(final_status(&counts(1, 0, 1, 0), false), JobStatus::Pending);
        assert_eq!(final_status(&counts(1, 0, 0, 1), true), JobStatus::Stopped);
        // Uno stop arrivato a lavoro finito non cambia l'esito.
        assert_eq!(
            final_status(&counts(0, 2, 0, 0), true),
            JobStatus::Completed
        );
    }
}
