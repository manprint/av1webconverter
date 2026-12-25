//! Configurazione del backend, caricata da file TOML e sovrascrivibile
//! tramite variabili d'ambiente (prefisso `AV1WC_`).

use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// Modalità di codifica supportate.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EncodingMode {
    /// Qualità costante: bitrate variabile, `tune` libero.
    #[default]
    Crf,
    /// Dimensione finale desiderata: VBR a due passaggi, impone `tune=0`.
    TargetSize,
    /// Codifica a qualità costante preceduta da un'analisi VMAF che sceglie il
    /// CRF: si parte dal CRF impostato e si cerca il valore più alto che resta
    /// sopra la soglia di qualità.
    VmafAnalysis,
}

/// Codec di destinazione del job: la sezione AV1 (SVT-AV1) o la sezione
/// H264, che riproduce `convert_h264.sh`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Codec {
    #[default]
    Av1,
    H264,
}

/// Contenitore dell'output H.264 (`CONTAINER` dello script).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum H264Container {
    #[default]
    Mp4,
    Mkv,
}

impl H264Container {
    pub fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }

    /// Nome del muxer ffmpeg: il file temporaneo non ha l'estensione finale
    /// come unica garanzia del formato.
    pub fn muxer(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "matroska",
        }
    }
}

pub const H264_PRESETS: &[&str] = &[
    "ultrafast",
    "superfast",
    "veryfast",
    "faster",
    "fast",
    "medium",
    "slow",
    "slower",
    "veryslow",
    "placebo",
];

pub const H264_PROFILES: &[&str] = &["baseline", "main", "high", "high10", "high422", "high444"];

/// Livello scelto da `ffmpeg::h264` in base a risoluzione e frame rate.
pub const H264_LEVEL_AUTO: &str = "auto";

pub const H264_LEVELS: &[&str] = &[
    H264_LEVEL_AUTO,
    "1",
    "1b",
    "1.1",
    "1.2",
    "1.3",
    "2",
    "2.1",
    "2.2",
    "3",
    "3.1",
    "3.2",
    "4",
    "4.1",
    "4.2",
    "5",
    "5.1",
    "5.2",
    "6",
    "6.1",
    "6.2",
];

pub const H264_AUDIO_CODECS: &[&str] = &["libopus", "aac"];

/// Frequenze accettate da libopus; aac accetta anche le altre comuni.
const OPUS_SAMPLE_RATES: &[u32] = &[8_000, 12_000, 16_000, 24_000, 48_000];
const AAC_SAMPLE_RATES: &[u32] = &[
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000,
];

/// Opzioni ammesse in `x264_extra`. Il testo libero finisce nella riga di
/// comando: con una lista chiusa non può aggiungere input, output o formati.
pub const H264_EXTRA_OPTIONS: &[&str] = &[
    "tune",
    "x264opts",
    "x264-params",
    "bf",
    "refs",
    "b_strategy",
    "b-pyramid",
    "subq",
    "me_method",
    "me_range",
    "trellis",
    "psy",
    "psy-rd",
    "deblock",
    "maxrate",
    "bufsize",
    "minrate",
    "sc_threshold",
    "rc-lookahead",
    "weightp",
    "weightb",
    "direct-pred",
    "partitions",
    "mixed-refs",
    "8x8dct",
    "fast-pskip",
    "mbtree",
    "aq-strength",
    "qcomp",
    "qmin",
    "qmax",
    "coder",
    "crf_max",
    "nal-hrd",
    "forced-idr",
    "a53cc",
];

/// Parametri della sezione H264: gli stessi della sezione CONFIG di
/// `convert_h264.sh`, con gli stessi default. Preset, AQ e denoise vengono dalle
/// misure in `docs/qualita-codifica.md`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct H264Params {
    /// `SUFFIX`: testo aggiunto al nome del file prima dell'estensione.
    pub suffix: String,
    /// `CONTAINER`: mp4 o mkv.
    pub container: H264Container,
    /// `OVERWRITE`: se falso un output già presente viene saltato.
    pub overwrite: bool,
    /// `CRF` di libx264 (0-51).
    pub crf: u8,
    /// `PRESET` di libx264 (ultrafast..placebo).
    pub preset: String,
    /// `GOP`: `-g`, distanza massima fra keyframe in fotogrammi.
    pub gop: u32,
    /// `KEYINT_MIN`: `-keyint_min`.
    pub keyint_min: u32,
    /// `AQ_MODE`: `-x264-params aq-mode=N` (0-3).
    pub aq_mode: u8,
    /// `AQ_STRENGTH`: `aq-strength` di x264 (0.0-3.0; 1.0 è il default di x264).
    pub aq_strength: f64,
    /// `PROFILE`: `-profile:v`.
    pub profile: String,
    /// `LEVEL`: `-level`, oppure `auto` per il più basso che contiene risoluzione
    /// e frame rate dell'output. Un livello troppo basso riduce i fotogrammi di
    /// riferimento (a 1080p con 3.1 restano 2) e dichiara un flusso fuori
    /// specifica.
    pub level: String,
    /// `PIX_FMT`: `-pix_fmt`.
    pub pix_fmt: String,
    /// `DENOISE`: filtro di denoise, vuoto (default) per disattivarlo: su
    /// sorgenti già compressi toglie più qualità dei byte che risparmia
    /// (`docs/qualita-codifica.md`).
    pub denoise: String,
    /// `X264_EXTRA`: opzioni ffmpeg aggiuntive, es. `-tune film`.
    pub x264_extra: String,
    /// `AUTO_HEIGHT`: sopra questa altezza si scende ad essa (AR mantenuto); 0 = off.
    pub auto_height: u32,
    /// `SCALE`: filtro di scala manuale; se non vuoto vince su `auto_height`.
    pub scale: String,
    /// `ACODEC`.
    pub audio_codec: String,
    /// `ABITRATE`.
    pub audio_bitrate: String,
    /// `ACHANNELS`.
    pub audio_channels: u8,
    /// `ASAMPLERATE`: libopus accetta solo 48 kHz e sottomultipli.
    pub audio_sample_rate: u32,
    /// `FASTSTART`: `-movflags +faststart`, solo per mp4.
    pub faststart: bool,
    /// `THREADS`: 0 lascia decidere a ffmpeg (tutti i core).
    pub threads: u32,
    /// `KEEP_METADATA`: copia metadati e capitoli del sorgente.
    pub keep_metadata: bool,
}

impl Default for H264Params {
    fn default() -> Self {
        Self {
            suffix: "_opt".to_string(),
            container: H264Container::Mp4,
            overwrite: false,
            crf: 27,
            preset: "slower".to_string(),
            gop: 240,
            keyint_min: 24,
            aq_mode: 3,
            aq_strength: 0.7,
            profile: "high".to_string(),
            level: H264_LEVEL_AUTO.to_string(),
            pix_fmt: "yuv420p".to_string(),
            denoise: String::new(),
            x264_extra: String::new(),
            auto_height: 480,
            scale: String::new(),
            audio_codec: "libopus".to_string(),
            audio_bitrate: "48k".to_string(),
            audio_channels: 2,
            audio_sample_rate: 48_000,
            faststart: true,
            threads: 0,
            keep_metadata: true,
        }
    }
}

impl H264Params {
    pub fn validate(&self) -> Result<(), String> {
        if !is_safe_output_suffix(&self.suffix) {
            return Err(
                "h264.suffix può contenere al massimo 128 caratteri ASCII tra lettere, numeri, punto, trattino e underscore"
                    .into(),
            );
        }
        if self.crf > 51 {
            return Err("h264.crf deve essere compreso fra 0 e 51".into());
        }
        if !H264_PRESETS.contains(&self.preset.as_str()) {
            return Err(format!(
                "h264.preset non valido: {} (ammessi: {})",
                self.preset,
                H264_PRESETS.join(", ")
            ));
        }
        if self.gop == 0 || self.gop > 3000 {
            return Err("h264.gop deve essere compreso fra 1 e 3000".into());
        }
        if self.keyint_min == 0 || self.keyint_min > self.gop {
            return Err("h264.keyint_min deve essere compreso fra 1 e il GOP".into());
        }
        if self.aq_mode > 3 {
            return Err("h264.aq_mode deve essere compreso fra 0 e 3".into());
        }
        if !(0.0..=3.0).contains(&self.aq_strength) {
            return Err("h264.aq_strength deve essere compreso fra 0 e 3".into());
        }
        if !H264_PROFILES.contains(&self.profile.as_str()) {
            return Err(format!(
                "h264.profile non valido: {} (ammessi: {})",
                self.profile,
                H264_PROFILES.join(", ")
            ));
        }
        if !H264_LEVELS.contains(&self.level.as_str()) {
            return Err(format!("h264.level non valido: {}", self.level));
        }
        if !is_safe_ffmpeg_token(&self.pix_fmt) || self.pix_fmt.contains(' ') {
            return Err("h264.pix_fmt contiene caratteri non ammessi".into());
        }
        if !self.denoise.is_empty() && !is_safe_filter(&self.denoise) {
            return Err("h264.denoise contiene caratteri non ammessi".into());
        }
        if !self.scale.is_empty() && !is_safe_filter(&self.scale) {
            return Err("h264.scale contiene caratteri non ammessi".into());
        }
        validate_x264_extra(&self.x264_extra)?;
        if self.auto_height != 0 && (self.auto_height < 16 || self.auto_height > 4320) {
            return Err(
                "h264.auto_height deve essere 0 (disattivo) oppure compreso fra 16 e 4320".into(),
            );
        }
        if !H264_AUDIO_CODECS.contains(&self.audio_codec.as_str()) {
            return Err(format!(
                "h264.audio_codec non valido: {} (ammessi: {})",
                self.audio_codec,
                H264_AUDIO_CODECS.join(", ")
            ));
        }
        if parse_bitrate(&self.audio_bitrate).is_none() {
            return Err(format!(
                "h264.audio_bitrate non valido: {} (attesi formati come 48k, 128k, 96000)",
                self.audio_bitrate
            ));
        }
        // Più di due canali riaprirebbe il problema del layout 5.1(side) con libopus.
        if !(1..=2).contains(&self.audio_channels) {
            return Err("h264.audio_channels deve essere 1 o 2".into());
        }
        let rates = if self.audio_codec == "libopus" {
            OPUS_SAMPLE_RATES
        } else {
            AAC_SAMPLE_RATES
        };
        if !rates.contains(&self.audio_sample_rate) {
            return Err(format!(
                "h264.audio_sample_rate {} non supportato da {}",
                self.audio_sample_rate, self.audio_codec
            ));
        }
        if self.threads > 256 {
            return Err("h264.threads deve essere compreso fra 0 (automatico) e 256".into());
        }
        Ok(())
    }

    /// Opzioni di `x264_extra` già divise, nell'ordine scritto dall'utente.
    pub fn extra_args(&self) -> Vec<String> {
        self.x264_extra
            .split_whitespace()
            .map(str::to_string)
            .collect()
    }
}

/// Filtri video scritti a mano (`DENOISE`, `SCALE`): l'alfabeto dei token
/// ffmpeg senza spazi né barre, così non possono citare file.
fn is_safe_filter(value: &str) -> bool {
    is_safe_ffmpeg_token(value) && !value.contains([' ', '/'])
}

/// `x264_extra` deve essere una sequenza di coppie `-opzione valore` con
/// opzioni della lista ammessa: un token isolato diventerebbe un file di output.
fn validate_x264_extra(value: &str) -> Result<(), String> {
    let tokens: Vec<&str> = value.split_whitespace().collect();
    if !tokens.len().is_multiple_of(2) {
        return Err("h264.x264_extra deve contenere coppie \"-opzione valore\"".into());
    }
    for pair in tokens.chunks(2) {
        let name = pair[0]
            .strip_prefix('-')
            .ok_or_else(|| format!("h264.x264_extra: atteso un'opzione, trovato {}", pair[0]))?;
        if !H264_EXTRA_OPTIONS.contains(&name) {
            return Err(format!(
                "h264.x264_extra: opzione -{name} non ammessa (ammesse: {})",
                H264_EXTRA_OPTIONS.join(", ")
            ));
        }
        let argument = pair[1];
        let numeric_negative = argument
            .strip_prefix('-')
            .is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()));
        if (argument.starts_with('-') && !numeric_negative)
            || argument.len() > 256
            || !argument
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "=:,.-_+".contains(c))
        {
            return Err(format!(
                "h264.x264_extra: valore non ammesso per -{name}: {argument}"
            ));
        }
    }
    Ok(())
}

/// Parametri di conversione. Sono i default di sistema letti dal file di
/// configurazione e, per ogni job, la copia editabile dal frontend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EncodingParams {
    /// Sezione del job: AV1 usa i campi seguenti, H264 usa `h264`.
    pub codec: Codec,
    /// Parametri della sezione H264, ignorati dai job AV1.
    pub h264: H264Params,
    pub mode: EncodingMode,
    /// Altezza massima dell'output; l'aspetto viene mantenuto e il SAR forzato
    /// a 1:1. Il valore `0` significa dimensione originale: nessun
    /// ridimensionamento e SAR del sorgente intatto.
    pub scale_height: u32,
    /// Constant Rate Factor, usato in modalità `crf` e `vmaf_analysis`.
    pub crf: u8,
    pub preset: u8,
    pub audio_bitrate: String,
    /// Passato a `-svtav1-params`. In modalità `target_size` viene forzato `tune=0`.
    pub svtav1_params: String,
    /// Bias di nitidezza di SVT-AV1 (`sharpness`, da -7 a 7). `0` non aggiunge
    /// la chiave e lascia decidere a SVT-AV1 o a `svtav1_params`.
    pub sharpness: i8,
    /// Bias del QP in base alla luminanza media (`luminance-qp-bias`, da 0 a
    /// 100). `0` non aggiunge la chiave; ha effetto solo in CRF.
    pub luminance_qp_bias: u8,
    pub pixel_format: String,
    /// Distanza massima fra keyframe (`-g`) in fotogrammi. Vale quando
    /// `keyint_seconds` è 0 e quando il frame rate del sorgente non è noto.
    pub keyint: u32,
    /// Distanza fra keyframe in secondi: `-g` diventa `round(fps × valore)`,
    /// così il GOP copre lo stesso tempo a 24 e a 60 fps. `0` usa `keyint`.
    pub keyint_seconds: f64,
    /// Numero di thread concessi a ffmpeg; `None` lascia decidere ffmpeg.
    pub cpus: Option<u32>,
    /// Periodo di aggiornamento del progresso, in secondi.
    pub progress_interval: f64,
    /// Dimensione finale desiderata in MB, obbligatoria in modalità `target_size`.
    pub target_size_mb: Option<f64>,
    /// Percentuale del target riservata all'overhead del contenitore MP4.
    pub size_margin_percent: f64,
    /// Testo aggiunto al nome del file convertito, prima dell'estensione MP4.
    pub suffix: String,
    /// Se falso, un output già presente viene saltato invece che riscritto.
    pub overwrite: bool,
    /// Se attivo, dopo la conversione viene misurato il VMAF dell'output
    /// rispetto al sorgente. Costa un passaggio ffmpeg in più, quindi resta opt-in.
    pub measure_vmaf: bool,
    /// Modello passato a `libvmaf` come `model=version=<valore>`.
    pub vmaf_model: String,
    /// Quanti spezzoni del sorgente vengono sondati in modalità di analisi.
    pub vmaf_segments: u32,
    /// Quanti CRF provare oltre a quello impostato, a passi di +2.
    pub crf_test_steps: u32,
    /// Qualità media minima che il CRF scelto deve garantire.
    pub vmaf_target: f64,
    /// Durata degli spezzoni sondati in modalità di analisi, in secondi.
    pub vmaf_segment_duration_seconds: f64,
}

impl Default for EncodingParams {
    fn default() -> Self {
        Self {
            codec: Codec::Av1,
            h264: H264Params::default(),
            mode: EncodingMode::Crf,
            scale_height: 480,
            crf: 47,
            preset: 1,
            audio_bitrate: "48k".to_string(),
            svtav1_params: "tune=5".to_string(),
            sharpness: 0,
            luminance_qp_bias: 0,
            pixel_format: "yuv420p10le".to_string(),
            keyint: 240,
            keyint_seconds: 10.0,
            cpus: None,
            progress_interval: 5.0,
            target_size_mb: None,
            size_margin_percent: 1.0,
            suffix: "_av1".to_string(),
            overwrite: false,
            measure_vmaf: false,
            vmaf_model: "vmaf_v1.0.16_5d0h".to_string(),
            vmaf_segments: 3,
            crf_test_steps: 3,
            vmaf_target: 93.0,
            vmaf_segment_duration_seconds: 30.0,
        }
    }
}

impl EncodingParams {
    /// Verifica i parametri prima di accettarli da config o dal frontend.
    pub fn validate(&self) -> Result<(), String> {
        // 0 è la sentinella di "dimensione originale": nessun ridimensionamento.
        if self.scale_height != 0 && (self.scale_height < 16 || self.scale_height > 4320) {
            return Err(
                "scale_height deve essere 0 (dimensione originale) oppure compreso fra 16 e 4320"
                    .into(),
            );
        }
        if self.crf > 63 {
            return Err("crf deve essere compreso fra 0 e 63".into());
        }
        if self.preset > 13 {
            return Err("preset deve essere compreso fra 0 e 13".into());
        }
        if parse_bitrate(&self.audio_bitrate).is_none() {
            return Err(format!(
                "audio_bitrate non valido: {} (attesi formati come 48k, 128k, 96000)",
                self.audio_bitrate
            ));
        }
        if !is_safe_ffmpeg_token(&self.svtav1_params) {
            return Err("svtav1_params contiene caratteri non ammessi".into());
        }
        if !(-7..=7).contains(&self.sharpness) {
            return Err("sharpness deve essere compreso fra -7 e 7".into());
        }
        if self.luminance_qp_bias > 100 {
            return Err("luminance_qp_bias deve essere compreso fra 0 e 100".into());
        }
        if !is_safe_ffmpeg_token(&self.pixel_format) {
            return Err("pixel_format contiene caratteri non ammessi".into());
        }
        if !is_safe_ffmpeg_token(&self.vmaf_model) {
            return Err("vmaf_model contiene caratteri non ammessi".into());
        }
        if !(1..=10).contains(&self.vmaf_segments) {
            return Err("vmaf_segments deve essere compreso fra 1 e 10".into());
        }
        if !(1..=10).contains(&self.crf_test_steps) {
            return Err("crf_test_steps deve essere compreso fra 1 e 10".into());
        }
        if !self.vmaf_target.is_finite() || !(0.0..=100.0).contains(&self.vmaf_target) {
            return Err("vmaf_target deve essere compreso fra 0 e 100".into());
        }
        if !(self.vmaf_segment_duration_seconds.is_finite()
            && (1.0..=300.0).contains(&self.vmaf_segment_duration_seconds))
        {
            return Err("vmaf_segment_duration_seconds deve essere compreso fra 1 e 300".into());
        }
        if self.keyint == 0 || self.keyint > 3000 {
            return Err("keyint deve essere compreso fra 1 e 3000".into());
        }
        if !(self.keyint_seconds.is_finite() && (0.0..=60.0).contains(&self.keyint_seconds)) {
            return Err("keyint_seconds deve essere compreso fra 0 (usa keyint) e 60".into());
        }
        if let Some(cpus) = self.cpus {
            if cpus == 0 || cpus > 256 {
                return Err("cpus deve essere compreso fra 1 e 256".into());
            }
        }
        if !(self.progress_interval.is_finite() && self.progress_interval > 0.0) {
            return Err("progress_interval deve essere un numero maggiore di zero".into());
        }
        if !(0.0..=50.0).contains(&self.size_margin_percent) {
            return Err("size_margin_percent deve essere compreso fra 0 e 50".into());
        }
        if !is_safe_output_suffix(&self.suffix) {
            return Err(
                "suffix può contenere al massimo 128 caratteri ASCII tra lettere, numeri, punto, trattino e underscore"
                    .into(),
            );
        }
        if self.mode == EncodingMode::TargetSize {
            match self.target_size_mb {
                Some(size) if size.is_finite() && size > 0.0 => {}
                _ => {
                    return Err(
                        "target_size_mb è obbligatorio e maggiore di zero in modalità target_size"
                            .into(),
                    )
                }
            }
        }
        self.h264.validate()
    }

    /// Nome dell'output: suffisso ed estensione dipendono dalla sezione.
    pub fn output_name(&self, stored_name: &str) -> String {
        match self.codec {
            Codec::Av1 => crate::state::output_name_for(stored_name, &self.suffix),
            Codec::H264 => crate::state::output_name_with_extension(
                stored_name,
                &self.h264.suffix,
                self.h264.container.extension(),
            ),
        }
    }

    /// `overwrite` della sezione del job.
    pub fn overwrite_effective(&self) -> bool {
        match self.codec {
            Codec::Av1 => self.overwrite,
            Codec::H264 => self.h264.overwrite,
        }
    }

    /// `tune=5` è accettato da SVT-AV1 in CRF e nell'analisi VMAF; in VBR a due
    /// passaggi si ricade su `tune=0`, l'unico compatibile.
    ///
    /// I campi dedicati `sharpness` e `luminance_qp_bias`, quando diversi dal
    /// default, hanno la precedenza su chiavi omonime già presenti in
    /// `svtav1_params`: la chiave viene rimossa dal testo libero e riscritta con
    /// il valore del campo. A `0` non viene aggiunta alcuna chiave.
    pub fn effective_svtav1_params(&self) -> String {
        let base = match self.mode {
            EncodingMode::Crf | EncodingMode::VmafAnalysis => self.svtav1_params.as_str(),
            EncodingMode::TargetSize => "tune=0",
        };
        let mut overrides: Vec<(&str, String)> = Vec::new();
        if self.sharpness != 0 {
            overrides.push(("sharpness", self.sharpness.to_string()));
        }
        if self.luminance_qp_bias != 0 {
            overrides.push(("luminance-qp-bias", self.luminance_qp_bias.to_string()));
        }
        overlay_svtav1_params(base, &overrides)
    }

    /// GOP passato a `-g`, in fotogrammi.
    ///
    /// Con `keyint_seconds` attivo il GOP dura lo stesso tempo a ogni frame
    /// rate: 240 fotogrammi fissi sono 10 s a 24 fps ma solo 4 s a 60 fps, e un
    /// GOP da 4 s costa dal 4 al 34% di file in più a parità di CRF senza
    /// guadagnare qualità. Senza un frame rate plausibile si torna a `keyint`.
    pub fn effective_keyint(&self, frame_rate: Option<(u64, u64)>) -> u32 {
        match fps_plausibile(frame_rate) {
            Some(fps) if self.keyint_seconds > 0.0 => {
                ((fps * self.keyint_seconds).round() as u32).max(1)
            }
            _ => self.keyint,
        }
    }
}

/// Frame rate del sorgente in fps, se plausibile. Alcuni contenitori VFR
/// dichiarano valori come 90000/1, che non descrivono il video: GOP e modello
/// VMAF li trattano come un frame rate assente.
pub fn fps_plausibile(frame_rate: Option<(u64, u64)>) -> Option<f64> {
    let (numerator, denominator) = frame_rate?;
    let fps = numerator as f64 / denominator as f64;
    (1.0..=1000.0).contains(&fps).then_some(fps)
}

/// Converte "48k" / "48K" / "48000" in bit al secondo.
pub fn parse_bitrate(value: &str) -> Option<u64> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (digits, multiplier) = match trimmed.chars().last()? {
        'k' | 'K' => (&trimmed[..trimmed.len() - 1], 1_000_u64),
        'm' | 'M' => (&trimmed[..trimmed.len() - 1], 1_000_000_u64),
        _ => (trimmed, 1),
    };
    let number: f64 = digits.parse().ok()?;
    if !number.is_finite() || number <= 0.0 {
        return None;
    }
    Some((number * multiplier as f64).round() as u64)
}

/// Rimuove da una lista `chiave=valore` separata da `:` le chiavi sostituite e
/// accoda i valori espliciti, così i campi dedicati vincono sul testo libero.
fn overlay_svtav1_params(base: &str, overrides: &[(&str, String)]) -> String {
    let mut parts: Vec<String> = base
        .split(':')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .filter(|part| {
            let key = part.split('=').next().unwrap_or_default().trim();
            !overrides.iter().any(|(name, _)| *name == key)
        })
        .map(str::to_string)
        .collect();
    parts.extend(
        overrides
            .iter()
            .map(|(name, value)| format!("{name}={value}")),
    );
    parts.join(":")
}

/// I valori che finiscono nella riga di comando di ffmpeg non passano da una
/// shell, ma restano comunque limitati a un alfabeto prevedibile.
fn is_safe_ffmpeg_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 512
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "=:,.-_+/ ".contains(c))
}

/// Il suffisso diventa parte di un nome file, quindi non può introdurre percorsi.
fn is_safe_output_suffix(value: &str) -> bool {
    value.len() <= 128
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub bind: IpAddr,
    pub port: u16,
    /// Dimensione massima di una singola richiesta di upload, in MB.
    pub max_upload_mb: u64,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            port: 8080,
            max_upload_mb: 8192,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub enabled: bool,
    pub username: String,
    pub password: String,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            username: "admin".to_string(),
            password: "changeme".to_string(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PathsConfig {
    /// Cartella dei file caricati, una sottocartella per job.
    pub input_dir: PathBuf,
    /// Cartella dei file convertiti, una sottocartella per job.
    pub output_dir: PathBuf,
    /// Stato dei job persistito su disco.
    pub data_dir: PathBuf,
    /// Log applicativi e log di conversione per file.
    pub log_dir: PathBuf,
}

impl Default for PathsConfig {
    fn default() -> Self {
        Self {
            input_dir: PathBuf::from("in"),
            output_dir: PathBuf::from("out"),
            data_dir: PathBuf::from("data"),
            log_dir: PathBuf::from("logs"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FfmpegConfig {
    pub ffmpeg_bin: PathBuf,
    pub ffprobe_bin: PathBuf,
}

impl Default for FfmpegConfig {
    fn default() -> Self {
        Self {
            ffmpeg_bin: PathBuf::from("ffmpeg"),
            ffprobe_bin: PathBuf::from("ffprobe"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct JobsConfig {
    /// Conversioni simultanee dentro un singolo job.
    pub default_concurrency: usize,
    /// Estensioni accettate in upload. Oggi MP4, la lista è estendibile.
    pub allowed_extensions: Vec<String>,
    /// Righe di log per file mantenute in memoria per la vista live.
    pub log_buffer_lines: usize,
}

impl Default for JobsConfig {
    fn default() -> Self {
        Self {
            default_concurrency: 1,
            allowed_extensions: vec![
                "mp4".into(),
                "mov".into(),
                "mkv".into(),
                "avi".into(),
                "webm".into(),
                "m4v".into(),
                "ts".into(),
                "mpg".into(),
                "mpeg".into(),
                "wmv".into(),
            ],
            log_buffer_lines: 500,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SlackConfig {
    pub enabled: bool,
    pub webhook_url: String,
    pub notify_on_job_completed: bool,
    pub notify_on_job_failed: bool,
    pub notify_on_file_failed: bool,
}

impl Default for SlackConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            webhook_url: String::new(),
            notify_on_job_completed: true,
            notify_on_job_failed: true,
            notify_on_file_failed: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LoggingConfig {
    /// Filtro `tracing` (es. `info`, `av1webconverter=debug,tower_http=info`).
    pub level: String,
    /// Log strutturati JSON su file, oltre al log leggibile su stdout.
    pub json_file: bool,
}

impl Default for LoggingConfig {
    fn default() -> Self {
        Self {
            level: "info".to_string(),
            json_file: true,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub server: ServerConfig,
    pub auth: AuthConfig,
    pub paths: PathsConfig,
    pub ffmpeg: FfmpegConfig,
    pub jobs: JobsConfig,
    pub slack: SlackConfig,
    pub logging: LoggingConfig,
    /// Parametri di conversione proposti a ogni nuovo job.
    pub encoding: EncodingParams,
}

impl Config {
    /// Carica la configurazione dal percorso indicato; se il file non esiste
    /// vengono usati i default.
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let mut config = match path {
            Some(path) if path.exists() => {
                let text = std::fs::read_to_string(path)
                    .with_context(|| format!("lettura configurazione {}", path.display()))?;
                toml::from_str(&text)
                    .with_context(|| format!("parsing configurazione {}", path.display()))?
            }
            Some(path) => {
                tracing::warn!(path = %path.display(), "file di configurazione assente, uso i default");
                Self::default()
            }
            None => Self::default(),
        };
        config.apply_env_overrides();
        config.validate()?;
        Ok(config)
    }

    /// Le variabili d'ambiente hanno la precedenza sul file: servono a
    /// configurare il container senza montare un TOML.
    fn apply_env_overrides(&mut self) {
        use std::env::var;

        if let Ok(value) = var("AV1WC_BIND") {
            if let Ok(parsed) = value.parse() {
                self.server.bind = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_PORT") {
            if let Ok(parsed) = value.parse() {
                self.server.port = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_MAX_UPLOAD_MB") {
            if let Ok(parsed) = value.parse() {
                self.server.max_upload_mb = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_AUTH_ENABLED") {
            self.auth.enabled = matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes");
        }
        if let Ok(value) = var("AV1WC_AUTH_USERNAME") {
            self.auth.username = value;
        }
        if let Ok(value) = var("AV1WC_AUTH_PASSWORD") {
            self.auth.password = value;
        }
        if let Ok(value) = var("AV1WC_INPUT_DIR") {
            self.paths.input_dir = PathBuf::from(value);
        }
        if let Ok(value) = var("AV1WC_OUTPUT_DIR") {
            self.paths.output_dir = PathBuf::from(value);
        }
        if let Ok(value) = var("AV1WC_DATA_DIR") {
            self.paths.data_dir = PathBuf::from(value);
        }
        if let Ok(value) = var("AV1WC_LOG_DIR") {
            self.paths.log_dir = PathBuf::from(value);
        }
        if let Ok(value) = var("AV1WC_FFMPEG_BIN") {
            self.ffmpeg.ffmpeg_bin = PathBuf::from(value);
        }
        if let Ok(value) = var("AV1WC_FFPROBE_BIN") {
            self.ffmpeg.ffprobe_bin = PathBuf::from(value);
        }
        if let Ok(value) = var("AV1WC_DEFAULT_CONCURRENCY") {
            if let Ok(parsed) = value.parse() {
                self.jobs.default_concurrency = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_SLACK_WEBHOOK_URL") {
            self.slack.webhook_url = value;
            self.slack.enabled = !self.slack.webhook_url.is_empty();
        }
        if let Ok(value) = var("AV1WC_SLACK_ENABLED") {
            self.slack.enabled =
                matches!(value.to_ascii_lowercase().as_str(), "1" | "true" | "yes");
        }
        if let Ok(value) = var("AV1WC_LOG_LEVEL") {
            self.logging.level = value;
        }
        if let Ok(value) = var("AV1WC_CRF") {
            if let Ok(parsed) = value.parse() {
                self.encoding.crf = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_PRESET") {
            if let Ok(parsed) = value.parse() {
                self.encoding.preset = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_SCALE_HEIGHT") {
            if let Ok(parsed) = value.parse() {
                self.encoding.scale_height = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_AUDIO_BITRATE") {
            self.encoding.audio_bitrate = value;
        }
        if let Ok(value) = var("AV1WC_SVTAV1_PARAMS") {
            self.encoding.svtav1_params = value;
        }
        if let Ok(value) = var("AV1WC_SHARPNESS") {
            if let Ok(parsed) = value.parse() {
                self.encoding.sharpness = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_LUMINANCE_QP_BIAS") {
            if let Ok(parsed) = value.parse() {
                self.encoding.luminance_qp_bias = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_KEYINT_SECONDS") {
            if let Ok(parsed) = value.parse::<f64>() {
                self.encoding.keyint_seconds = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_PROGRESS_INTERVAL") {
            if let Ok(parsed) = value.parse() {
                self.encoding.progress_interval = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_MEASURE_VMAF") {
            if let Ok(parsed) = value.parse::<bool>() {
                self.encoding.measure_vmaf = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_VMAF_MODEL") {
            self.encoding.vmaf_model = value;
        }
        if let Ok(value) = var("AV1WC_VMAF_SEGMENTS") {
            if let Ok(parsed) = value.parse::<u32>() {
                self.encoding.vmaf_segments = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_CRF_TEST_STEPS") {
            if let Ok(parsed) = value.parse::<u32>() {
                self.encoding.crf_test_steps = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_VMAF_TARGET") {
            if let Ok(parsed) = value.parse::<f64>() {
                self.encoding.vmaf_target = parsed;
            }
        }
        if let Ok(value) = var("AV1WC_VMAF_SEGMENT_DURATION_SECONDS") {
            if let Ok(parsed) = value.parse::<f64>() {
                self.encoding.vmaf_segment_duration_seconds = parsed;
            }
        }
    }

    fn validate(&self) -> Result<()> {
        self.encoding.validate().map_err(|message| {
            anyhow::anyhow!("parametri di codifica di default non validi: {message}")
        })?;
        if self.jobs.default_concurrency == 0 || self.jobs.default_concurrency > 64 {
            anyhow::bail!("jobs.default_concurrency deve essere compreso fra 1 e 64");
        }
        if self.auth.enabled && (self.auth.username.is_empty() || self.auth.password.is_empty()) {
            anyhow::bail!("auth abilitata ma username o password sono vuoti");
        }
        if self.slack.enabled && !self.slack.webhook_url.starts_with("https://") {
            anyhow::bail!("slack.webhook_url deve essere un URL https quando slack è abilitato");
        }
        Ok(())
    }

    /// Crea le cartelle di lavoro e le riporta in forma assoluta.
    pub fn prepare_directories(&mut self) -> Result<()> {
        for dir in [
            &mut self.paths.input_dir,
            &mut self.paths.output_dir,
            &mut self.paths.data_dir,
            &mut self.paths.log_dir,
        ] {
            std::fs::create_dir_all(&*dir)
                .with_context(|| format!("creazione cartella {}", dir.display()))?;
            *dir = dir
                .canonicalize()
                .with_context(|| format!("risoluzione cartella {}", dir.display()))?;
        }
        std::fs::create_dir_all(self.paths.data_dir.join("jobs"))?;
        std::fs::create_dir_all(self.paths.data_dir.join("tmp"))?;
        std::fs::create_dir_all(self.paths.log_dir.join("jobs"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_bitrate_accetta_suffissi() {
        assert_eq!(parse_bitrate("48k"), Some(48_000));
        assert_eq!(parse_bitrate("128K"), Some(128_000));
        assert_eq!(parse_bitrate("1.5M"), Some(1_500_000));
        assert_eq!(parse_bitrate("96000"), Some(96_000));
        assert_eq!(parse_bitrate(""), None);
        assert_eq!(parse_bitrate("abc"), None);
        assert_eq!(parse_bitrate("0k"), None);
    }

    #[test]
    fn parametri_di_default_sono_validi() {
        assert!(EncodingParams::default().validate().is_ok());
    }

    #[test]
    fn target_size_richiede_una_dimensione() {
        let mut params = EncodingParams {
            mode: EncodingMode::TargetSize,
            ..Default::default()
        };
        assert!(params.validate().is_err());
        params.target_size_mb = Some(300.0);
        assert!(params.validate().is_ok());
    }

    #[test]
    fn sharpness_e_luminance_di_default_non_aggiungono_chiavi() {
        let params = EncodingParams::default();
        assert_eq!(params.sharpness, 0);
        assert_eq!(params.luminance_qp_bias, 0);
        assert_eq!(params.effective_svtav1_params(), "tune=5");
    }
    #[test]
    fn sharpness_e_luminance_fuori_intervallo_sono_rifiutati() {
        let mut params = EncodingParams {
            sharpness: -8,
            ..Default::default()
        };
        assert!(params.validate().is_err());
        params.sharpness = 8;
        assert!(params.validate().is_err());
        params.sharpness = -7;
        assert!(params.validate().is_ok());
        params.sharpness = 7;
        assert!(params.validate().is_ok());
        params.luminance_qp_bias = 101;
        assert!(params.validate().is_err());
        params.luminance_qp_bias = 100;
        assert!(params.validate().is_ok());
    }
    #[test]
    fn i_campi_dedicati_vincono_su_svtav1_params() {
        let params = EncodingParams {
            svtav1_params: "tune=5:sharpness=-2:luminance-qp-bias=20".into(),
            sharpness: 4,
            luminance_qp_bias: 35,
            ..Default::default()
        };
        assert_eq!(
            params.effective_svtav1_params(),
            "tune=5:sharpness=4:luminance-qp-bias=35"
        );
    }
    #[test]
    fn i_campi_dedicati_restano_in_modalita_target_size() {
        let params = EncodingParams {
            mode: EncodingMode::TargetSize,
            target_size_mb: Some(300.0),
            svtav1_params: "tune=5:sharpness=-2".into(),
            sharpness: -3,
            luminance_qp_bias: 10,
            ..Default::default()
        };
        assert_eq!(
            params.effective_svtav1_params(),
            "tune=0:sharpness=-3:luminance-qp-bias=10"
        );
    }
    #[test]
    fn target_size_forza_tune_zero() {
        let params = EncodingParams {
            mode: EncodingMode::TargetSize,
            target_size_mb: Some(300.0),
            svtav1_params: "tune=5".into(),
            ..Default::default()
        };
        assert_eq!(params.effective_svtav1_params(), "tune=0");
    }

    #[test]
    fn la_modalita_di_analisi_non_forza_tune_zero() {
        let params = EncodingParams {
            mode: EncodingMode::VmafAnalysis,
            svtav1_params: "tune=5".into(),
            ..Default::default()
        };
        assert_eq!(params.effective_svtav1_params(), "tune=5");
        let target = EncodingParams {
            mode: EncodingMode::TargetSize,
            target_size_mb: Some(300.0),
            svtav1_params: "tune=5".into(),
            ..Default::default()
        };
        assert_eq!(target.effective_svtav1_params(), "tune=0");
    }

    #[test]
    fn i_parametri_di_analisi_hanno_i_default_attesi() {
        let params = EncodingParams::default();
        assert_eq!(params.vmaf_segments, 3);
        assert_eq!(params.crf_test_steps, 3);
        assert_eq!(params.vmaf_target, 93.0);
        assert_eq!(params.vmaf_segment_duration_seconds, 30.0);
    }

    #[test]
    fn i_parametri_di_analisi_fuori_intervallo_sono_rifiutati() {
        let mut params = EncodingParams {
            vmaf_segments: 0,
            ..Default::default()
        };
        assert!(params.validate().is_err());
        params.vmaf_segments = 3;
        params.crf_test_steps = 11;
        assert!(params.validate().is_err());
        params.crf_test_steps = 3;
        params.vmaf_target = 150.0;
        assert!(params.validate().is_err());
        params.vmaf_target = 93.0;
        params.vmaf_segment_duration_seconds = 0.5;
        assert!(params.validate().is_err());
        params.vmaf_segment_duration_seconds = 301.0;
        assert!(params.validate().is_err());
    }

    #[test]
    fn il_gop_dura_dieci_secondi_a_ogni_frame_rate() {
        let params = EncodingParams::default();
        assert_eq!(params.keyint_seconds, 10.0);
        assert_eq!(params.effective_keyint(Some((24000, 1001))), 240);
        assert_eq!(params.effective_keyint(Some((25, 1))), 250);
        assert_eq!(params.effective_keyint(Some((30000, 1001))), 300);
        assert_eq!(params.effective_keyint(Some((50, 1))), 500);
        assert_eq!(params.effective_keyint(Some((60000, 1001))), 599);
    }

    #[test]
    fn senza_frame_rate_affidabile_il_gop_torna_a_keyint() {
        let params = EncodingParams::default();
        assert_eq!(params.effective_keyint(None), 240);
        assert_eq!(params.effective_keyint(Some((90000, 1))), 240);
        let fisso = EncodingParams {
            keyint_seconds: 0.0,
            keyint: 120,
            ..Default::default()
        };
        assert_eq!(fisso.effective_keyint(Some((60, 1))), 120);
    }

    #[test]
    fn i_frame_rate_dei_contenitori_vfr_non_sono_plausibili() {
        let ntsc = fps_plausibile(Some((30000, 1001))).unwrap();
        assert!((ntsc - 29.97).abs() < 0.001);
        assert_eq!(fps_plausibile(Some((90000, 1))), None);
        assert_eq!(fps_plausibile(Some((1, 0))), None);
        assert_eq!(fps_plausibile(None), None);
    }

    #[test]
    fn keyint_seconds_fuori_intervallo_e_rifiutato() {
        for value in [-1.0, 60.5, f64::NAN] {
            let params = EncodingParams {
                keyint_seconds: value,
                ..Default::default()
            };
            assert!(params.validate().is_err(), "accettato: {value}");
        }
        let params = EncodingParams {
            keyint_seconds: 0.0,
            ..Default::default()
        };
        assert!(params.validate().is_ok());
    }

    #[test]
    fn parametri_svtav1_rifiutano_iniezioni() {
        let params = EncodingParams {
            svtav1_params: "tune=5; rm -rf /".into(),
            ..Default::default()
        };
        assert!(params.validate().is_err());
    }

    #[test]
    fn la_misura_vmaf_e_disattiva_per_default() {
        let params = EncodingParams::default();
        assert!(!params.measure_vmaf);
        assert_eq!(params.vmaf_model, "vmaf_v1.0.16_5d0h");
    }

    #[test]
    fn il_modello_vmaf_rifiuta_caratteri_non_ammessi() {
        let params = EncodingParams {
            vmaf_model: "vmaf; rm -rf /".into(),
            ..Default::default()
        };
        assert!(params.validate().is_err());
    }

    #[test]
    fn il_modello_vmaf_accetta_i_nomi_built_in() {
        for model in ["vmaf_v1.0.16_5d0h", "vmaf_v0.6.1neg"] {
            let params = EncodingParams {
                vmaf_model: model.into(),
                ..Default::default()
            };
            assert!(params.validate().is_ok(), "modello rifiutato: {model}");
        }
    }

    #[test]
    fn suffix_di_output_e_validato() {
        let mut params = EncodingParams::default();
        assert_eq!(params.suffix, "_av1");
        params.suffix = "_convertito-v2.1".into();
        assert!(params.validate().is_ok());
        params.suffix = "../fuori".into();
        assert!(params.validate().is_err());
    }

    #[test]
    fn altezza_zero_significa_dimensione_originale() {
        let params = EncodingParams {
            scale_height: 0,
            ..Default::default()
        };
        assert!(params.validate().is_ok());
    }

    #[test]
    fn altezza_fra_uno_e_quindici_e_rifiutata() {
        let params = EncodingParams {
            scale_height: 8,
            ..Default::default()
        };
        let error = params.validate().expect_err("8 deve essere rifiutato");
        assert!(error.contains("0 (dimensione originale)"));
    }

    #[test]
    fn altezza_oltre_il_massimo_e_rifiutata() {
        let params = EncodingParams {
            scale_height: 4321,
            ..Default::default()
        };
        assert!(params.validate().is_err());
    }

    #[test]
    fn altezza_zero_da_ambiente_e_accettata() {
        let mut config = Config::default();
        config.encoding.scale_height = 0;
        assert!(config.validate().is_ok());
    }

    #[test]
    fn config_di_default_e_valida() {
        assert!(Config::default().validate().is_ok());
    }

    fn h264(modifica: impl FnOnce(&mut H264Params)) -> Result<(), String> {
        let mut params = H264Params::default();
        modifica(&mut params);
        params.validate()
    }

    #[test]
    fn i_default_h264_sono_quelli_dello_script_e_validi() {
        let params = H264Params::default();
        assert_eq!(params.suffix, "_opt");
        assert_eq!(params.crf, 27);
        assert_eq!(params.preset, "slower");
        assert_eq!(params.aq_strength, 0.7);
        assert_eq!(params.denoise, "");
        assert_eq!(params.auto_height, 480);
        assert!(params.validate().is_ok());
    }

    #[test]
    fn x264_extra_accetta_solo_coppie_di_opzioni_ammesse() {
        assert!(h264(|p| p.x264_extra = "-tune film".into()).is_ok());
        assert!(h264(|p| p.x264_extra = "-tune film -deblock -1:-1".into()).is_ok());
        assert!(h264(|p| p.x264_extra = "-tune".into()).is_err());
        assert!(h264(|p| p.x264_extra = "altro.mp4 -tune".into()).is_err());
        assert!(h264(|p| p.x264_extra = "-i segreto".into()).is_err());
        assert!(h264(|p| p.x264_extra = "-tune ../film".into()).is_err());
        assert!(h264(|p| p.x264_extra = "-tune -y".into()).is_err());
    }

    #[test]
    fn parametri_h264_fuori_intervallo_sono_rifiutati() {
        assert!(h264(|p| p.crf = 52).is_err());
        assert!(h264(|p| p.preset = "lentissimo".into()).is_err());
        assert!(h264(|p| p.keyint_min = 300).is_err());
        assert!(h264(|p| p.aq_mode = 4).is_err());
        assert!(h264(|p| p.aq_strength = 3.1).is_err());
        assert!(h264(|p| p.aq_strength = f64::NAN).is_err());
        assert!(h264(|p| p.level = "9".into()).is_err());
        assert!(h264(|p| p.audio_channels = 6).is_err());
        assert!(h264(|p| p.audio_sample_rate = 44_100).is_err());
        assert!(h264(|p| {
            p.audio_codec = "aac".into();
            p.audio_sample_rate = 44_100;
        })
        .is_ok());
        assert!(h264(|p| p.denoise = "movie=/etc/passwd".into()).is_err());
        assert!(h264(|p| p.denoise = String::new()).is_ok());
        assert!(h264(|p| p.suffix = "../x".into()).is_err());
    }

    #[test]
    fn il_nome_di_output_dipende_dalla_sezione() {
        let mut params = EncodingParams::default();
        assert_eq!(params.output_name("film.mkv"), "film_av1.mp4");
        params.codec = Codec::H264;
        assert_eq!(params.output_name("film.mkv"), "film_opt.mp4");
        params.h264.container = H264Container::Mkv;
        assert_eq!(params.output_name("film.mp4"), "film_opt.mkv");
    }

    #[test]
    fn un_job_senza_codec_resta_av1() {
        let params: EncodingParams = serde_json::from_str(r#"{"crf": 40}"#).unwrap();
        assert_eq!(params.codec, Codec::Av1);
        assert_eq!(params.h264, H264Params::default());
    }
}
