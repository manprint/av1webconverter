//! Riga di comando della sezione H264: la stessa di `convert_h264.sh`
//! (libx264 + Opus, suffisso `_opt`), con `-progress` al posto di `-stats`
//! per leggere l'avanzamento come nella catena AV1.

use std::ffi::OsString;
use std::path::Path;

use crate::config::{fps_plausibile, H264Container, H264Params, H264_LEVEL_AUTO};
use crate::ffmpeg::encode::color_tag_filter;
use crate::ffmpeg::probe::MediaInfo;

/// Filtro di scala: `SCALE` manuale se impostato, altrimenti il downscale
/// automatico a `AUTO_HEIGHT` quando il sorgente è più alto (AR mantenuto).
///
/// Nello script `SCALE` disattiva il downscale automatico ma poi non viene
/// aggiunto ai filtri; qui vale come override, come dichiara il suo commento.
pub fn scale_filter(params: &H264Params, info: &MediaInfo) -> Option<String> {
    if !params.scale.is_empty() {
        return Some(params.scale.clone());
    }
    let height = info.height.unwrap_or(0);
    (params.auto_height > 0 && height > params.auto_height).then(|| {
        // libx264 in 4:2:0 vuole dimensioni pari.
        format!("scale=-2:{}:flags=lanczos", params.auto_height / 2 * 2)
    })
}

/// Senza scala un sorgente con larghezza o altezza dispari farebbe fallire
/// libx264 ("width not divisible by 2"): si toglie la riga o colonna in più,
/// senza ricampionare l'immagine.
fn even_size_filter(info: &MediaInfo) -> Option<String> {
    let odd = |size: Option<u32>| size.is_some_and(|size| size % 2 == 1);
    (odd(info.width) || odd(info.height)).then(|| "crop=trunc(iw/2)*2:trunc(ih/2)*2".to_string())
}

/// Catena `-vf`: scala, denoise, tag colore. `None` se non serve alcun filtro.
///
/// I tag colore seguono la stessa regola della catena AV1: un HD senza tag
/// ridotto a 480p verrebbe mostrato con la matrice BT.601.
pub fn video_filter(params: &H264Params, info: &MediaInfo) -> Option<String> {
    let denoise = (!params.denoise.is_empty()).then(|| params.denoise.clone());
    let filters: Vec<String> = [
        scale_filter(params, info).or_else(|| even_size_filter(info)),
        denoise,
        color_tag_filter(info),
    ]
    .into_iter()
    .flatten()
    .collect();
    (!filters.is_empty()).then(|| filters.join(","))
}

/// Livelli H.264 con macroblocchi al secondo e per fotogramma (Tabella A-1).
/// Il 4.1 manca perché rispetto al 4 alza solo il bitrate.
const LEVEL_LIMITS: &[(&str, f64, u32)] = &[
    ("3.1", 108_000.0, 3_600),
    ("3.2", 216_000.0, 5_120),
    ("4", 245_760.0, 8_192),
    ("4.2", 522_240.0, 8_704),
    ("5", 589_824.0, 22_080),
    ("5.1", 983_040.0, 36_864),
    ("5.2", 2_073_600.0, 36_864),
];

/// Livello più basso che contiene risoluzione e frame rate dell'output.
///
/// Lasciato a sé x264 sceglie il livello dai fotogrammi di riferimento del
/// preset: a 1080p dichiarerebbe 5.0, rifiutato da molti TV. Con il livello
/// indicato riduce invece i riferimenti a quelli ammessi. `None` (nessun
/// `-level`) se le dimensioni finali non sono note o superano la tabella.
fn auto_level(params: &H264Params, info: &MediaInfo) -> Option<&'static str> {
    if !params.scale.is_empty() {
        return None;
    }
    let (mut width, mut height) = (info.width?, info.height?);
    if scale_filter(params, info).is_some() {
        width =
            (f64::from(width) * f64::from(params.auto_height) / f64::from(height)).ceil() as u32;
        height = params.auto_height;
    }
    let macroblocks = width.div_ceil(16) * height.div_ceil(16);
    let per_second = f64::from(macroblocks) * fps_plausibile(info.frame_rate).unwrap_or(30.0);
    LEVEL_LIMITS
        .iter()
        .find(|(_, max_per_second, max_frame)| {
            macroblocks <= *max_frame && per_second <= *max_per_second
        })
        .map(|(level, ..)| *level)
}

/// Divide `x264_extra` fra il valore di `-x264-params` e le altre opzioni.
///
/// ffmpeg tiene solo l'ultimo `-x264-params`: passarne un secondo cancellerebbe
/// `aq-mode`, quindi le chiavi dell'utente si accodano a quelle dei campi e, a
/// parità di chiave, vincono.
fn split_x264_params(params: &H264Params) -> (String, Vec<String>) {
    let mut x264_params = vec![format!(
        "aq-mode={}:aq-strength={}",
        params.aq_mode, params.aq_strength
    )];
    let mut others = Vec::new();
    for pair in params.extra_args().chunks(2) {
        match pair {
            [option, value] if option == "-x264-params" => x264_params.push(value.clone()),
            pair => others.extend_from_slice(pair),
        }
    }
    (x264_params.join(":"), others)
}

/// Comando completo di una conversione H.264, in un solo passaggio.
pub fn build_h264_args(
    params: &H264Params,
    progress_interval: f64,
    info: &MediaInfo,
    input: &Path,
    output: &Path,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec![
        "-nostdin".into(),
        "-hide_banner".into(),
        "-loglevel".into(),
        "warning".into(),
        "-nostats".into(),
        "-stats_period".into(),
        format!("{progress_interval}").into(),
        "-progress".into(),
        "pipe:1".into(),
        "-y".into(),
        "-i".into(),
        input.as_os_str().to_owned(),
        "-map".into(),
        "0:v:0".into(),
    ];
    // Lo script codifica solo la prima traccia audio.
    if info.has_audio() {
        args.extend(["-map".into(), "0:a:0".into()]);
    }
    // ffmpeg copia metadati e capitoli anche senza opzioni: per escluderli va
    // chiesto con -1.
    let metadata = if params.keep_metadata { "0" } else { "-1" };
    args.extend([
        "-map_metadata".into(),
        metadata.into(),
        "-map_chapters".into(),
        metadata.into(),
    ]);
    let (x264_params, extra_args) = split_x264_params(params);
    args.extend([
        "-c:v".into(),
        "libx264".into(),
        "-crf".into(),
        params.crf.to_string().into(),
        "-preset".into(),
        params.preset.clone().into(),
        "-g".into(),
        params.gop.to_string().into(),
        "-keyint_min".into(),
        params.keyint_min.to_string().into(),
        "-x264-params".into(),
        x264_params.into(),
        "-profile:v".into(),
        params.profile.clone().into(),
        "-pix_fmt".into(),
        params.pix_fmt.clone().into(),
    ]);
    let level = if params.level == H264_LEVEL_AUTO {
        auto_level(params, info)
    } else {
        Some(params.level.as_str())
    };
    if let Some(level) = level {
        args.extend(["-level".into(), level.into()]);
    }
    if let Some(filter) = video_filter(params, info) {
        args.extend(["-vf".into(), filter.into()]);
    }
    args.extend(extra_args.into_iter().map(OsString::from));
    if params.threads > 0 {
        args.extend(["-threads".into(), params.threads.to_string().into()]);
    }
    if info.has_audio() {
        args.extend([
            "-c:a".into(),
            params.audio_codec.clone().into(),
            "-b:a".into(),
            params.audio_bitrate.clone().into(),
            "-ac".into(),
            params.audio_channels.to_string().into(),
            "-ar".into(),
            params.audio_sample_rate.to_string().into(),
        ]);
    } else {
        args.push("-an".into());
    }
    if params.container == H264Container::Mp4 && params.faststart {
        args.extend(["-movflags".into(), "+faststart".into()]);
    }
    args.extend([
        "-f".into(),
        params.container.muxer().into(),
        output.as_os_str().to_owned(),
    ]);
    args
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn info(height: u32, audio_streams: u32) -> MediaInfo {
        MediaInfo {
            duration_seconds: 60.0,
            frame_rate: Some((25, 1)),
            estimated_frames: 1500,
            audio_streams,
            source_audio_bitrate_bps: None,
            width: Some((height * 16 / 9).next_multiple_of(2)),
            height: Some(height),
            color_space: Some("bt709".into()),
            color_primaries: Some("bt709".into()),
            color_transfer: Some("bt709".into()),
        }
    }

    fn argomenti(params: &H264Params, info: &MediaInfo) -> Vec<String> {
        build_h264_args(
            params,
            5.0,
            info,
            &PathBuf::from("in.mkv"),
            &PathBuf::from("out.mp4"),
        )
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect()
    }

    fn valore_di(args: &[String], option: &str) -> Option<String> {
        args.iter()
            .position(|arg| arg == option)
            .map(|index| args[index + 1].clone())
    }

    #[test]
    fn i_default_riproducono_lo_script() {
        let args = argomenti(&H264Params::default(), &info(1080, 1));
        assert_eq!(valore_di(&args, "-c:v").as_deref(), Some("libx264"));
        assert_eq!(valore_di(&args, "-crf").as_deref(), Some("27"));
        assert_eq!(valore_di(&args, "-preset").as_deref(), Some("slower"));
        assert_eq!(valore_di(&args, "-level").as_deref(), Some("3.1"));
        assert_eq!(valore_di(&args, "-g").as_deref(), Some("240"));
        assert_eq!(valore_di(&args, "-keyint_min").as_deref(), Some("24"));
        assert_eq!(
            valore_di(&args, "-x264-params").as_deref(),
            Some("aq-mode=3:aq-strength=0.7")
        );
        assert_eq!(valore_di(&args, "-profile:v").as_deref(), Some("high"));
        assert_eq!(valore_di(&args, "-pix_fmt").as_deref(), Some("yuv420p"));
        assert_eq!(
            valore_di(&args, "-vf").as_deref(),
            Some("scale=-2:480:flags=lanczos")
        );
        assert_eq!(valore_di(&args, "-c:a").as_deref(), Some("libopus"));
        assert_eq!(valore_di(&args, "-b:a").as_deref(), Some("48k"));
        assert_eq!(valore_di(&args, "-ac").as_deref(), Some("2"));
        assert_eq!(valore_di(&args, "-ar").as_deref(), Some("48000"));
        assert_eq!(valore_di(&args, "-movflags").as_deref(), Some("+faststart"));
        assert_eq!(valore_di(&args, "-map_metadata").as_deref(), Some("0"));
        assert!(args.windows(2).any(|pair| pair == ["-map", "0:a:0"]));
        assert!(!args.contains(&"-threads".to_string()));
        assert_eq!(args.last().map(String::as_str), Some("out.mp4"));
    }

    #[test]
    fn sotto_l_altezza_automatica_non_si_scala() {
        let params = H264Params {
            denoise: "hqdn3d=1:1:4:4".into(),
            ..H264Params::default()
        };
        let args = argomenti(&params, &info(480, 1));
        assert_eq!(valore_di(&args, "-vf").as_deref(), Some("hqdn3d=1:1:4:4"));
    }

    #[test]
    fn senza_filtri_vf_viene_omesso() {
        let params = H264Params {
            auto_height: 0,
            ..H264Params::default()
        };
        let args = argomenti(&params, &info(1080, 1));
        assert!(!args.contains(&"-vf".to_string()));
    }

    #[test]
    fn la_scala_manuale_vince_sull_automatica() {
        let params = H264Params {
            scale: "scale=-2:360".into(),
            ..H264Params::default()
        };
        let args = argomenti(&params, &info(1080, 1));
        assert_eq!(valore_di(&args, "-vf").as_deref(), Some("scale=-2:360"));
    }

    #[test]
    fn senza_audio_si_usa_an() {
        let args = argomenti(&H264Params::default(), &info(720, 0));
        assert!(args.contains(&"-an".to_string()));
        assert!(!args.contains(&"-c:a".to_string()));
        assert!(!args.iter().any(|arg| arg == "0:a:0"));
    }

    #[test]
    fn un_sorgente_dispari_viene_ritagliato_a_dimensioni_pari() {
        let params = H264Params {
            ..H264Params::default()
        };
        let dispari = MediaInfo {
            width: Some(853),
            height: Some(479),
            ..info(479, 1)
        };
        let args = argomenti(&params, &dispari);
        assert_eq!(
            valore_di(&args, "-vf").as_deref(),
            Some("crop=trunc(iw/2)*2:trunc(ih/2)*2")
        );
        // Con il downscale ci pensa già la scala.
        let args = argomenti(&params, &info(1081, 1));
        assert!(valore_di(&args, "-vf").unwrap().starts_with("scale=-2:480"));
    }

    #[test]
    fn le_chiavi_x264_dell_utente_si_uniscono_all_aq() {
        let params = H264Params {
            aq_mode: 3,
            x264_extra: "-tune film -x264-params rc-lookahead=60:qcomp=0.7".into(),
            ..H264Params::default()
        };
        let args = argomenti(&params, &info(480, 1));
        assert_eq!(
            valore_di(&args, "-x264-params").as_deref(),
            Some("aq-mode=3:aq-strength=0.7:rc-lookahead=60:qcomp=0.7")
        );
        assert_eq!(
            args.iter().filter(|arg| *arg == "-x264-params").count(),
            1,
            "ffmpeg tiene solo l'ultimo -x264-params"
        );
        assert_eq!(valore_di(&args, "-tune").as_deref(), Some("film"));
    }

    #[test]
    fn un_hd_senza_tag_colore_viene_dichiarato_bt709() {
        let senza_tag = |height| MediaInfo {
            color_space: None,
            color_primaries: None,
            color_transfer: None,
            ..info(height, 1)
        };
        let args = argomenti(&H264Params::default(), &senza_tag(1080));
        let filter = valore_di(&args, "-vf").unwrap();
        assert!(
            filter.ends_with("setparams=colorspace=bt709:color_primaries=bt709:color_trc=bt709"),
            "{filter}"
        );
        let args = argomenti(&H264Params::default(), &senza_tag(480));
        assert!(!valore_di(&args, "-vf")
            .unwrap_or_default()
            .contains("setparams"));
    }

    #[test]
    fn un_livello_esplicito_viene_passato_a_ffmpeg() {
        let params = H264Params {
            level: "4.1".into(),
            ..H264Params::default()
        };
        let args = argomenti(&params, &info(480, 1));
        assert_eq!(valore_di(&args, "-level").as_deref(), Some("4.1"));
    }

    #[test]
    fn il_livello_automatico_segue_risoluzione_e_frame_rate() {
        let livello = |auto_height, height, fps| {
            let params = H264Params {
                auto_height,
                ..H264Params::default()
            };
            let info = MediaInfo {
                frame_rate: fps,
                ..info(height, 1)
            };
            valore_di(&argomenti(&params, &info), "-level")
        };
        // Conta la dimensione dopo la scala, non quella del sorgente.
        assert_eq!(livello(480, 2160, Some((25, 1))).as_deref(), Some("3.1"));
        assert_eq!(livello(0, 720, Some((30, 1))).as_deref(), Some("3.1"));
        assert_eq!(livello(0, 720, Some((60, 1))).as_deref(), Some("3.2"));
        assert_eq!(livello(0, 1080, Some((25, 1))).as_deref(), Some("4"));
        assert_eq!(livello(0, 1080, Some((60, 1))).as_deref(), Some("4.2"));
        assert_eq!(livello(0, 2160, Some((24, 1))).as_deref(), Some("5.1"));
        assert_eq!(livello(0, 1080, None).as_deref(), Some("4"));
        assert_eq!(livello(0, 4320, Some((60, 1))), None);

        // Una scala manuale rende ignota la dimensione finale.
        let params = H264Params {
            scale: "scale=-2:720".into(),
            ..H264Params::default()
        };
        assert!(!argomenti(&params, &info(1080, 1)).contains(&"-level".to_string()));
    }

    #[test]
    fn mkv_senza_faststart_extra_e_thread() {
        let params = H264Params {
            container: H264Container::Mkv,
            x264_extra: "-tune film".into(),
            threads: 4,
            keep_metadata: false,
            ..H264Params::default()
        };
        let args = argomenti(&params, &info(720, 1));
        assert!(!args.contains(&"-movflags".to_string()));
        assert_eq!(valore_di(&args, "-map_metadata").as_deref(), Some("-1"));
        assert_eq!(valore_di(&args, "-map_chapters").as_deref(), Some("-1"));
        assert_eq!(valore_di(&args, "-tune").as_deref(), Some("film"));
        assert_eq!(valore_di(&args, "-threads").as_deref(), Some("4"));
        assert_eq!(valore_di(&args, "-f").as_deref(), Some("matroska"));
    }
}
