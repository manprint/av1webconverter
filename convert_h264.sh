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
PRESET="slower"               # ultrafast..veryslow
GOP=240                       # -g : distanza massima keyframe
KEYINT_MIN=24                 # -keyint_min
AQ_MODE=3                     # x264 aq-mode (3 = auto-variance + bias dark)
AQ_STRENGTH=0.7               # x264 aq-strength (1.0 = default di x264)
PROFILE="high"
LEVEL="auto"                  # auto = da risoluzione e frame rate; 3.1 = fino a 720p30; 4 = 1080p
PIX_FMT="yuv420p"
DENOISE=""                    # solo per sorgenti con molta grana, es. "hqdn3d=1:1:4:4": sugli altri costa qualita'
X264_EXTRA=""                 # es. "-tune film"; un -x264-params si unisce ad AQ_*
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

# File in lavorazione, rimosso se lo script viene interrotto
PARTIAL=""
trap '[[ -n $PARTIAL ]] && rm -f "$PARTIAL"; true' EXIT
trap 'exit 130' INT TERM

# Un HD senza tag colore e' BT.709: ridotto a 480p i player userebbero BT.601.
# Si aggiungono solo i tag mancanti, e solo se quelli presenti sono BT.709.
color_tags() {
  local in=$1 w=$2 h=$3 key opt value missing=""
  (( w >= 1280 || h >= 720 )) || return 0
  for key in color_space:colorspace color_primaries:color_primaries color_transfer:color_trc; do
    opt=${key#*:}
    value=$(ffprobe -v error -select_streams v:0 -show_entries "stream=${key%%:*}" \
      -of default=nw=1:nk=1 "$in" | head -1)
    case $value in
      bt709) ;;
      ""|unknown|unspecified|N/A) missing+=":${opt}=bt709" ;;
      *) return 0 ;;
    esac
  done
  [[ -z $missing ]] || printf 'setparams=%s' "${missing#:}"
}

# Livello piu' basso che contiene l'output (Tabella A-1 di H.264: macroblocchi
# per fotogramma e al secondo). x264 da solo lo sceglie dai fotogrammi di
# riferimento e a 1080p dichiara 5.0, rifiutato da molti TV.
auto_level() {
  local in=$1 w=$2 h=$3 out_h=$4 fps
  [[ -z $SCALE ]] || return 0   # dimensione finale ignota
  fps=$(ffprobe -v error -select_streams v:0 -show_entries stream=avg_frame_rate \
    -of default=nw=1:nk=1 "$in" | head -1)
  LC_ALL=C awk -v w="$w" -v h="$h" -v oh="${out_h:-0}" -v fps="$fps" 'BEGIN {
    split(fps, r, "/"); f = (r[2] > 0) ? r[1] / r[2] : 0
    if (f < 1 || f > 1000) f = 30
    if (oh > 0) { w = w * oh / h; h = oh }
    mb = int((w + 15) / 16) * int((h + 15) / 16)
    n = split("3.1 108000 3600 3.2 216000 5120 4 245760 8192 4.2 522240 8704 5 589824 22080 5.1 983040 36864 5.2 2073600 36864", t, " ")
    if (mb == 0) exit
    for (i = 1; i <= n; i += 3) if (mb <= t[i+2] && mb * f <= t[i+1]) { print t[i]; exit }
  }'
}

convert() {
  local in=$1
  [[ -f $in ]] || { warn "file non trovato: $in"; return 1; }

  local base out tmp
  base=${in%.*}
  out="${base}${SUFFIX}.${CONTAINER}"
  # Il nome finale compare solo a conversione riuscita: un'interruzione non deve
  # lasciare un file tronco che al giro dopo verrebbe saltato come gia' fatto.
  tmp="${base}${SUFFIX}.part.${CONTAINER}"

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
  # ffmpeg copia metadati e capitoli anche senza opzioni: per escluderli serve -1
  local meta=-1
  [[ $KEEP_METADATA -eq 1 ]] && meta=0
  cmd+=(-map_metadata "$meta" -map_chapters "$meta")

  local -a vf=()
  if [[ -n $SCALE ]]; then
    vf+=("$SCALE")
  elif [[ -n $auto_scale ]]; then
    vf+=("$auto_scale")
  elif (( vw % 2 || vh % 2 )); then
    vf+=("crop=trunc(iw/2)*2:trunc(ih/2)*2")   # libx264 rifiuta dimensioni dispari
  fi
  [[ -n $DENOISE ]] && vf+=("$DENOISE")
  local tag
  tag=$(color_tags "$in" "$vw" "$vh")
  [[ -n $tag ]] && vf+=("$tag")

  # ffmpeg tiene solo l'ultimo -x264-params: le chiavi dell'utente si accodano
  local x264="aq-mode=${AQ_MODE}:aq-strength=${AQ_STRENGTH}" i
  local -a words=() extra=()
  read -ra words <<<"$X264_EXTRA"
  for ((i = 0; i < ${#words[@]}; i++)); do
    if [[ ${words[i]} == "-x264-params" ]]; then
      x264+=":${words[i+1]:-}"; i=$((i + 1))
    else
      extra+=("${words[i]}")
    fi
  done

  cmd+=(-c:v "$VCODEC" -crf "$CRF" -preset "$PRESET"
        -g "$GOP" -keyint_min "$KEYINT_MIN"
        -x264-params "$x264"
        -profile:v "$PROFILE" -pix_fmt "$PIX_FMT")
  local level=$LEVEL
  [[ $level == "auto" ]] && level=$(auto_level "$in" "$vw" "$vh" "${auto_scale:+$AUTO_HEIGHT}")
  [[ -n $level ]] && cmd+=(-level "$level")
  [[ ${#vf[@]} -gt 0 ]] && cmd+=(-vf "$(IFS=,; echo "${vf[*]}")")
  [[ ${#extra[@]} -gt 0 ]] && cmd+=("${extra[@]}")
  [[ $THREADS -gt 0 ]] && cmd+=(-threads "$THREADS")

  if [[ -n ${has_audio:-} ]]; then
    cmd+=(-c:a "$ACODEC" -b:a "$ABITRATE" -ac "$ACHANNELS" -ar "$ASAMPLERATE")
  else
    cmd+=(-an)
  fi

  [[ $CONTAINER == "mp4" && $FASTSTART -eq 1 ]] && cmd+=(-movflags +faststart)

  log "IN : $in  ($(human "$size_in"), $(LC_ALL=C printf '%.1f' "$dur")s)"
  log "OUT: $out"
  log "CFG: crf=$CRF preset=$PRESET g=$GOP aq=$AQ_MODE:$AQ_STRENGTH dn='$DENOISE' audio=$ACODEC@$ABITRATE"

  local t0 t1
  t0=$(date +%s)
  PARTIAL=$tmp
  if ! "${cmd[@]}" "$tmp"; then
    warn "encoding fallito: $in"; rm -f "$tmp"; PARTIAL=""; return 1
  fi
  mv -f "$tmp" "$out"; PARTIAL=""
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
