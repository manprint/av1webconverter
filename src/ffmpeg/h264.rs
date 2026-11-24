//! Riga di comando della sezione H264: la stessa di `convert_h264.sh`
//! (libx264 + Opus, suffisso `_opt`), con `-progress` al posto di `-stats`
//! per leggere l'avanzamento come nella catena AV1.

use std::ffi::OsString;
use std::path::Path;

use crate::config::{H264Container, H264Params};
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
    (params.auto_height > 0 && height > params.auto_height)
        .then(|| format!("scale=-2:{}:flags=lanczos", params.auto_height))
}

/// Catena `-vf`: scala, poi denoise. `None` se non serve alcun filtro.
pub fn video_filter(params: &H264Params, info: &MediaInfo) -> Option<String> {
    let denoise = (!params.denoise.is_empty()).then(|| params.denoise.clone());
    let filters: Vec<String> = [scale_filter(params, info), denoise]
        .into_iter()
        .flatten()
        .collect();
    (!filters.is_empty()).then(|| filters.join(","))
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
    if params.keep_metadata {
        args.extend([
            "-map_metadata".into(),
            "0".into(),
            "-map_chapters".into(),
            "0".into(),
        ]);
    }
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
        format!("aq-mode={}", params.aq_mode).into(),
        "-profile:v".into(),
        params.profile.clone().into(),
        "-level".into(),
        params.level.clone().into(),
        "-pix_fmt".into(),
        params.pix_fmt.clone().into(),
    ]);
    if let Some(filter) = video_filter(params, info) {
        args.extend(["-vf".into(), filter.into()]);
    }
    args.extend(params.extra_args().into_iter().map(OsString::from));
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
            width: Some(height * 16 / 9),
            height: Some(height),
            color_space: None,
            color_primaries: None,
            color_transfer: None,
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
        assert_eq!(valore_di(&args, "-preset").as_deref(), Some("slow"));
        assert_eq!(valore_di(&args, "-g").as_deref(), Some("240"));
        assert_eq!(valore_di(&args, "-keyint_min").as_deref(), Some("24"));
        assert_eq!(
            valore_di(&args, "-x264-params").as_deref(),
            Some("aq-mode=3")
        );
        assert_eq!(valore_di(&args, "-profile:v").as_deref(), Some("high"));
        assert_eq!(valore_di(&args, "-level").as_deref(), Some("3.1"));
        assert_eq!(valore_di(&args, "-pix_fmt").as_deref(), Some("yuv420p"));
        assert_eq!(
            valore_di(&args, "-vf").as_deref(),
            Some("scale=-2:480:flags=lanczos,hqdn3d=2:2:8:8")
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
        let args = argomenti(&H264Params::default(), &info(480, 1));
        assert_eq!(valore_di(&args, "-vf").as_deref(), Some("hqdn3d=2:2:8:8"));
    }

    #[test]
    fn senza_filtri_vf_viene_omesso() {
        let params = H264Params {
            denoise: String::new(),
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
            denoise: String::new(),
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
        assert!(!args.contains(&"-map_metadata".to_string()));
        assert_eq!(valore_di(&args, "-tune").as_deref(), Some("film"));
        assert_eq!(valore_di(&args, "-threads").as_deref(), Some("4"));
        assert_eq!(valore_di(&args, "-f").as_deref(), Some("matroska"));
    }
}
