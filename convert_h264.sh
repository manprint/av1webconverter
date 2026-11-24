#!/usr/bin/env bash
# ============================================================================
# convert_h264.sh - ricompressione H.264 / Opus con suffisso "_opt"
#
# Uso:
#   ./convert_h264.sh [file_input ...]
#   ./convert_h264.sh                 # elabora tutti i *.mp4 presenti in cwd
#
# Output: <nome>_opt.<CONTAINER> nella stessa cartella dell'input.
# ============================================================================
set -euo pipefail

# ------------------------------- CONFIG -------------------------------------
SUFFIX="_opt"                 # suffisso aggiunto al nome file
CONTAINER="mp4"               # contenitore output: mkv | mp4
OVERWRITE=0                   # 1 = sovrascrive output esistente

# --- Video H.264 (libx264) ---
VCODEC="libx264"
CRF=27                        # qualità costante (18=alta, 23=media, 28=bassa)
PRESET="slow"                 # ultrafast..veryslow
GOP=240                       # -g : distanza massima keyframe
KEYINT_MIN=24                 # -keyint_min
AQ_MODE=3                     # x264 aq-mode (3 = auto-variance + bias dark)
PROFILE="high"
LEVEL="3.1"                   # 3.1 = fino a 720p30; 4.0 = 1080p
PIX_FMT="yuv420p"
DENOISE="hqdn3d=2:2:8:8"      # denoise leggero; "" per disattivare
X264_EXTRA=""                 # es. "-tune film"
AUTO_HEIGHT=480               # se l'input e' piu' alto di cosi' -> downscale a 480p (AR mantenuto). 0 = off
SCALE=""                      # override manuale del filtro di scala; se non vuoto vince su AUTO_HEIGHT

# --- Audio Opus ---
ACODEC="libopus"
ABITRATE="48k"
ACHANNELS=2
ASAMPLERATE=48000             # opus supporta solo 48 kHz
AUDIO_COPY_FALLBACK=1         # 1 = se non c'è traccia audio, non fallire

# --- Altro ---
FASTSTART=1                   # 1 = +faststart (solo mp4): moov all'inizio
THREADS=0                     # 0 = auto (tutti i core)
KEEP_METADATA=1               # 1 = copia metadati e capitoli
# ----------------------------- FINE CONFIG -----------------------------------

log()  { printf '\033[1;36m[h264]\033[0m %s\n' "$*"; }
warn() { printf '\033[1;33m[h264] ATTENZIONE:\033[0m %s\n' "$*" >&2; }
die()  { printf '\033[1;31m[h264] ERRORE:\033[0m %s\n' "$*" >&2; exit 1; }

command -v ffmpeg  >/dev/null || die "ffmpeg non trovato"
command -v ffprobe >/dev/null || die "ffprobe non trovato"

human() { awk -v b="$1" 'BEGIN{ s="B KB MB GB"; split(s,u," "); i=1;
  while (b>=1024 && i<4) { b/=1024; i++ } printf "%.1f %s", b, u[i] }'; }

convert() {
  local in=$1
  [[ -f $in ]] || { warn "file non trovato: $in"; return 1; }

  local base out
  base=${in%.*}
  out="${base}${SUFFIX}.${CONTAINER}"

  [[ $out == "$in" ]] && { warn "input e output coincidono: $in"; return 1; }
  if [[ -e $out && $OVERWRITE -ne 1 ]]; then
    warn "output esiste, salto (OVERWRITE=0): $out"; return 1
  fi

  # durata, presenza audio, dimensioni
  local dur has_audio size_in
  dur=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$in")
  has_audio=$(ffprobe -v error -select_streams a -show_entries stream=index -of csv=p=0 "$in" | head -1 || true)
  size_in=$(stat -c%s "$in")

  # --- normalizzazione risoluzione: <= AUTO_HEIGHT passa intatto, > AUTO_HEIGHT scende a AUTO_HEIGHT (AR intatto) ---
  local vw vh auto_scale=""
  read -r vw vh <<<"$(ffprobe -v error -select_streams v:0 \
      -show_entries stream=width,height -of csv=p=0 "$in" | head -1 | tr ',' ' ')"
  vw=${vw:-0}; vh=${vh:-0}
  if [[ -z $SCALE && $AUTO_HEIGHT -gt 0 && $vh -gt $AUTO_HEIGHT ]]; then
    auto_scale="scale=-2:${AUTO_HEIGHT}:flags=lanczos"
    log "downscale: ${vw}x${vh} -> ${AUTO_HEIGHT}p (larghezza auto, AR invariato)"
  fi

  local -a cmd=(ffmpeg -hide_banner -loglevel warning -stats -y -i "$in" -map 0:v:0)
  if [[ -n ${has_audio:-} ]]; then
    cmd+=(-map 0:a:0)
  elif [[ $AUDIO_COPY_FALLBACK -eq 1 ]]; then
    warn "nessuna traccia audio in $in"
  fi
  [[ $KEEP_METADATA -eq 1 ]] && cmd+=(-map_metadata 0 -map_chapters 0)

  local -a vf=()
  [[ -n $auto_scale ]] && vf+=("$auto_scale")
  [[ -n $DENOISE ]] && vf+=("$DENOISE")

  cmd+=(-c:v "$VCODEC" -crf "$CRF" -preset "$PRESET"
        -g "$GOP" -keyint_min "$KEYINT_MIN"
        -x264-params "aq-mode=${AQ_MODE}"
        -profile:v "$PROFILE" -level "$LEVEL" -pix_fmt "$PIX_FMT")
  [[ ${#vf[@]} -gt 0 ]] && cmd+=(-vf "$(IFS=,; echo "${vf[*]}")")
  [[ -n $X264_EXTRA ]] && cmd+=($X264_EXTRA)
  [[ $THREADS -gt 0 ]] && cmd+=(-threads "$THREADS")

  if [[ -n ${has_audio:-} ]]; then
    cmd+=(-c:a "$ACODEC" -b:a "$ABITRATE" -ac "$ACHANNELS" -ar "$ASAMPLERATE")
  else
    cmd+=(-an)
  fi

  [[ $CONTAINER == "mp4" && $FASTSTART -eq 1 ]] && cmd+=(-movflags +faststart)

  log "IN : $in  ($(human "$size_in"), $(LC_ALL=C printf '%.1f' "$dur")s)"
  log "OUT: $out"
  log "CFG: crf=$CRF preset=$PRESET g=$GOP aq=$AQ_MODE dn='$DENOISE' audio=$ACODEC@$ABITRATE"

  local t0 t1
  t0=$(date +%s)
  if ! "${cmd[@]}" "$out"; then
    warn "encoding fallito: $in"; rm -f "$out"; return 1
  fi
  t1=$(date +%s)

  local size_out
  size_out=$(stat -c%s "$out")
  log "size: $(human "$size_in") -> $(human "$size_out")  ($(awk -v a="$size_in" -v b="$size_out" 'BEGIN{printf "%+.1f%%", (b/a-1)*100}'), $(awk -v a="$size_in" -v b="$size_out" 'BEGIN{printf "%+.1f MB", (b-a)/1048576}'))  in $(( (t1-t0)/60 ))m$(( (t1-t0)%60 ))s"
  log "fatto: $out"
}

main() {
  local -a files=()
  if [[ $# -gt 0 ]]; then
    files=("$@")
  else
    mapfile -d '' files < <(find . -maxdepth 1 -type f \
      \( -iname '*.mp4' -o -iname '*.mkv' -o -iname '*.mov' -o -iname '*.avi' -o -iname '*.m4v' \) \
      ! -name "*${SUFFIX}.*" -print0 | sort -z)
  fi
  [[ ${#files[@]} -eq 0 ]] && die "nessun file di input trovato"
  local rc=0
  for f in "${files[@]}"; do convert "$f" || rc=1; done
  return $rc
}

main "$@"
