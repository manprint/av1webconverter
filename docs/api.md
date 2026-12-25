# API HTTP

Tutte le rotte, incluso il frontend, sono protette da basic auth quando
`auth.enabled = true`. Unica eccezione: `GET /healthz`.

Gli errori hanno sempre corpo `{"error": "descrizione"}` con lo stato HTTP
corrispondente: `400` input non valido, `401` credenziali mancanti o errate,
`404` risorsa inesistente, `409` operazione incompatibile con lo stato corrente,
`413` upload oltre il limite, `500` errore interno (il dettaglio resta nei log).

## Salute e configurazione

### `GET /healthz`

Senza autenticazione. `{"status": "ok", "version": "0.1.0"}`.

### `GET /api/defaults`

Valori proposti dal backend a ogni nuovo job.

```json
{
  "params": { "mode": "crf", "crf": 47, "preset": 1, "scale_height": 480, "vmaf_segments": 3, "crf_test_steps": 3, "vmaf_target": 93.0, "...": "..." },
  "concurrency": 1,
  "allowed_extensions": ["mp4", "mov", "mkv"],
  "max_upload_mb": 8192
}
```

## Job

Un job è un contenitore logico di conversioni. Il corpo restituito (`JobView`) è
il job più i campi derivati `overall_progress` e `counts`.

```json
{
  "id": "f4a09854-c2a0-40be-8f9c-facce9cc67ad",
  "name": "Serie TV — stagione 1",
  "status": "running",
  "params": { "mode": "crf", "crf": 47, "preset": 1, "...": "..." },
  "concurrency": 1,
  "files": [
    {
      "id": "ad1c9172-4eb9-4c47-a7a1-f962302c8a54",
      "original_name": "stagione1/ep01.mp4",
      "stored_name": "ep01.mp4",
      "input_size_bytes": 4501234567,
      "output_size_bytes": null,
      "status": "running",
      "progress": {
        "percent": 42.3,
        "elapsed_seconds": 51.0,
        "total_seconds": 120.0,
        "frame": 1275,
        "total_frames": 3000,
        "written_bytes": 12400000,
        "bitrate": "1234kbits/s",
        "speed": "2.1x",
        "eta_seconds": 33.0,
        "pass": 1,
        "total_passes": 1
      },
      "error": null,
      "uploaded_at": "2026-07-25T21:31:47.651890991Z",
      "started_at": "2026-07-25T21:31:47.652561718Z",
      "finished_at": null
    }
  ],
  "error": null,
  "created_at": "2026-07-25T21:31:47.648692794Z",
  "started_at": "2026-07-25T21:31:47.652546982Z",
  "finished_at": null,
  "overall_progress": 42.3,
  "counts": { "total": 1, "pending": 0, "running": 1, "completed": 0, "skipped": 0, "failed": 0, "cancelled": 0 }
}
```

Stati del job: `pending`, `running`, `completed`, `failed`, `stopped`.
Stati del file: `pending`, `running`, `completed`, `skipped` (output già presente
con `overwrite` disattivo), `failed`, `cancelled`.

### `GET /api/jobs`

Elenco dei job, dal più recente.

### `POST /api/jobs`

```json
{ "name": "Serie TV", "params": { "crf": 40, "suffix": "_av1" }, "concurrency": 2 }
```

`params` e `concurrency` sono opzionali: se assenti si usano i default del
backend. I campi di `params` omessi restano al loro default. Risponde con la
`JobView` creata.

`params.suffix` viene aggiunto allo stem di ogni output, prima di `.mp4`;
il default è `_av1`. Può contenere lettere e numeri ASCII, `.`, `-` e `_`
(massimo 128 caratteri).

`params.scale_height` è l'altezza massima dell'output in pixel: `0` significa
dimensione originale, cioè nessun ridimensionamento e rapporto dei pixel del
sorgente conservato. Sono ammessi `0` e i valori fra 16 e 4320; l'interfaccia
web propone un sottoinsieme di valori comuni, l'API accetta tutto l'intervallo.

`params.keyint_seconds` (default `10`) è la distanza fra keyframe in secondi: il
backend la converte in frame dal frame rate del sorgente,
`round(fps × keyint_seconds)`. Sono ammessi i valori fra 0 e 60. Con `0` vale
`params.keyint`, in frame (default `240`, fra 1 e 3000), usato anche quando il
frame rate del sorgente non è rilevabile.

`params.measure_vmaf` abilita la misura VMAF dopo la conversione (default
`false`). `params.vmaf_model` seleziona il modello built-in di libvmaf (default
`vmaf_v1.0.16_5d0h`). Il nome del modello deve contenere solo caratteri sicuri;
un valore non valido viene rifiutato con `400`. La misura è un passaggio ffmpeg
aggiuntivo e non modifica l'output pubblicato.

Con un sorgente da 45 fps in su, un modello v1 (`vmaf_v1.0.16_5d0h`,
`_3d0h`, `_3d0h_2160`, `_1d5h_2160`) viene sostituito dalla sua variante
`_hfr_`, tarata su 50/60 fps; misura e analisi usano lo stesso modello. Gli
altri modelli restano invariati. `files[].vmaf.model` e
`files[].vmaf_analysis.modello` riportano il modello effettivamente usato.

`params.mode` può essere `crf` (qualità costante), `target_size` (VBR a due
passaggi) oppure `vmaf_analysis` (analisi preliminare su spezzoni, seguita dalla
codifica CRF a un passaggio con il CRF scelto).

`params.sharpness` (default `0`, da `-7` a `7`) e `params.luminance_qp_bias`
(default `0`, da `0` a `100`) sono inoltrati a SVT-AV1 come `sharpness` e
`luminance-qp-bias` dentro `-svtav1-params`. A `0` la chiave non viene aggiunta;
con un valore diverso da `0` il campo ha la precedenza su un'eventuale chiave
omonima già presente in `svtav1_params`. `luminance-qp-bias` ha effetto solo in
CRF, mentre `sharpness` vale in tutte le modalità. Un valore fuori intervallo
fa rispondere `400`.

In modalità `vmaf_analysis` si possono impostare i parametri seguenti:

| Parametro | Default | Intervallo | Effetto |
| --------- | ------- | ---------- | ------- |
| `vmaf_segments` | `3` | `1..=10` | numero di spezzoni casuali sondati per ogni CRF |
| `crf_test_steps` | `3` | `1..=10` | CRF aggiuntivi provati a passi di 2 |
| `vmaf_target` | `93.0` | `0..=100` | VMAF medio minimo richiesto |
| `vmaf_segment_duration_seconds` | `30.0` | `1..=300` | durata di ogni spezzone sondato, in secondi |

Un valore fuori intervallo per uno dei tre parametri fa rispondere la creazione
del job con `400`. `progress.total_passes` in questa modalità comprende anche
le sonde: due passaggi per ogni sonda, oltre alla codifica finale.

Quando `measure_vmaf` è attivo, `progress.total_passes` include anche il
passaggio della misura.

#### Sezione H264

`params.codec` sceglie la sezione del job: `av1` (default, anche per i job
persistiti prima della sezione H264) o `h264`. Un job `h264` ignora i campi
AV1 (`mode`, `crf`, `suffix`, `overwrite`, `measure_vmaf`, …) e usa solo
`params.h264`, che riproduce la sezione CONFIG di `convert_h264.sh`:

| Parametro | Default | Valori | Opzione ffmpeg |
| --------- | ------- | ------ | -------------- |
| `suffix` | `_opt` | ASCII `[A-Za-z0-9._-]`, max 128 | nome output |
| `container` | `mp4` | `mp4`, `mkv` | estensione e muxer |
| `overwrite` | `false` | | output esistente saltato |
| `crf` | `27` | `0..=51` | `-crf` |
| `preset` | `slower` | `ultrafast`..`placebo` | `-preset` |
| `gop` | `240` | `1..=3000` | `-g` |
| `keyint_min` | `24` | `1..=gop` | `-keyint_min` |
| `aq_mode` | `3` | `0..=3` | `-x264-params aq-mode=N` |
| `aq_strength` | `0.7` | `0..=3` | `-x264-params aq-strength=N` |
| `profile` | `high` | `baseline`, `main`, `high`, `high10`, `high422`, `high444` | `-profile:v` |
| `level` | `auto` | `auto` o livelli H.264 (`1`..`6.2`) | `-level`; `auto` = il più basso che contiene risoluzione e frame rate dell'output |
| `pix_fmt` | `yuv420p` | | `-pix_fmt` |
| `denoise` | `""` | filtro, vuoto = off | `-vf` |
| `x264_extra` | `""` | coppie `-opzione valore` da lista chiusa | accodate |
| `auto_height` | `480` | `0` (off) o `16..=4320` | `scale=-2:H:flags=lanczos` se il sorgente è più alto |
| `scale` | `""` | filtro, vince su `auto_height` | `-vf` |
| `audio_codec` | `libopus` | `libopus`, `aac` | `-c:a` |
| `audio_bitrate` | `48k` | | `-b:a` |
| `audio_channels` | `2` | `1`, `2` | `-ac` |
| `audio_sample_rate` | `48000` | libopus: 48000 e sottomultipli | `-ar` |
| `faststart` | `true` | solo mp4 | `-movflags +faststart` |
| `threads` | `0` | `0` (auto) `..=256` | `-threads` |
| `keep_metadata` | `true` | | `-map_metadata` e `-map_chapters`: `0` copia, `-1` esclude |

`x264_extra` accetta solo opzioni di una lista chiusa (`tune`, `x264-params`,
`bf`, `refs`, `deblock`, `maxrate`, `bufsize`, …) con valori senza `/`: un token
isolato diventerebbe un file di output. Valori non validi fanno rispondere `400`.
Le chiavi di un `-x264-params` scritto qui si uniscono a quelle dei campi AQ e, a
parità di chiave, vincono.

Le misure dietro i default sono in [qualita-codifica.md](qualita-codifica.md#sezione-h264).

### `GET /api/jobs/{job_id}`

Un singolo job.

Il campo `files[].vmaf` è `null` se la misura non è stata richiesta o il file
non è ancora stato convertito. Dopo una misura contiene:

```json
{
  "score": 95.5,
  "min": 80.1,
  "harmonic_mean": 95.0,
  "model": "vmaf_v1.0.16_5d0h",
  "duration_seconds": 12.4,
  "error": null
}
```

In caso di fallimento `score`, `min` e `harmonic_mean` possono essere `null`;
`error` contiene il motivo senza far fallire la conversione del file.

Il campo `files[].vmaf_analysis` è `null` se il file non è stato convertito in
modalità `vmaf_analysis`. Altrimenti contiene:

```json
{
  "crf_scelto": 44,
  "crf_di_partenza": 40,
  "target": 93.0,
  "modello": "vmaf_v1.0.16_5d0h",
  "motivo": "sopra_soglia",
  "segmenti": [
    { "indice": 0, "inizio_secondi": 12.0, "durata_secondi": 30.0 }
  ],
  "risultati": [
    { "crf": 42, "vmaf_medio": 95.1, "bitrate_medio_bps": 1200000, "vmaf_per_segmento": [95.0] },
    { "crf": 44, "vmaf_medio": 93.8, "bitrate_medio_bps": 980000, "vmaf_per_segmento": [93.8] }
  ],
  "duration_seconds": 12.4,
  "error": null
}
```

`motivo` può essere `sopra_soglia`, `tutti_sopra_soglia`,
`nessuno_sopra_soglia` o `analisi_non_eseguibile`. `risultati[]` contiene una
riga per ogni CRF provato, con `crf`, `vmaf_medio`, `bitrate_medio_bps` e
`vmaf_per_segmento[]`; i valori numerici possono essere `null` se la misura non
è riuscita. Se nessun CRF supera il target, viene usato il CRF impostato
dall'utente.

### `PATCH /api/jobs/{job_id}`

```json
{ "name": "nuovo nome", "params": { "crf": 45, "preset": 6, "suffix": "_web" }, "concurrency": 3 }
```

Tutti i campi sono opzionali. `params` e `concurrency` non sono modificabili
mentre il job è in esecuzione (`409`): quei valori sono già in uso da ffmpeg.

### `POST /api/jobs/{job_id}/start`

Avvia la conversione dei file in stato `pending`. La risposta contiene già la
`JobView` con stato `running`, così il pulsante Ferma è subito attivo. `400` se
il job non ha file o non ha nulla in attesa, `409` se è già in esecuzione.

### `POST /api/jobs/{job_id}/stop`

Interrompe il job: i processi ffmpeg attivi vengono terminati e i file in corso
passano a `cancelled`. Il primo output non vuoto disponibile viene conservato
nella cartella del job come `<nome>_parziale.mkv` (o `.mp4`); ffmpeg riceve
SIGINT per finalizzare l'output prima della chiusura, con SIGKILL dopo 30 s se
non esce. Il file resta
scaricabile con l'endpoint del singolo file e incluso nello ZIP. Se l'output
finale era già stato pubblicato, resta quello. I file già convertiti restano
scaricabili anche dal job interrotto (`GET /api/jobs/{job_id}/download`). I file
non ancora iniziati restano `pending` e un nuovo avvio riparte da lì.

### `POST /api/jobs/{job_id}/files/{file_id}/start`
Avvia la conversione del solo file in stato `pending`; gli altri file restano in
attesa. Il job passa a `running`; a fine conversione torna `pending` se restano
file in attesa, altrimenti prende lo stato dei file (`completed`, `failed`). Per
avviare i file rimasti si usa `POST /api/jobs/{job_id}/start`. `404` se il file
non appartiene al job, `409` se il job è in esecuzione o il file non è `pending`.
Risponde con la `JobView` aggiornata.

### `POST /api/jobs/{job_id}/files/{file_id}/stop`
Ferma il solo file in stato `running`, senza interrompere il job: gli altri file
continuano e quelli ancora `pending` partono normalmente. Il file passa a
`cancelled` e conserva l'eventuale parziale come sopra. Risponde con la
`JobView` aggiornata; `404` se il file non appartiene al job, `409` se non è in
conversione.

### `DELETE /api/jobs/{job_id}`

Elimina il job in qualsiasi stato: interrompe il lavoro in corso e rimuove
sorgenti, output, log e stato persistito.

```json
{ "deleted": "f4a09854-c2a0-40be-8f9c-facce9cc67ad" }
```

## File

### `POST /api/jobs/{job_id}/files`

`multipart/form-data`, una o più parti con un `filename`. Per l'upload di
cartelle il frontend usa il percorso relativo come nome della parte: viene
conservato in `original_name` per la visualizzazione, mentre su disco si usa un
nome ripulito e reso univoco (`stored_name`). L'unicità ignora l'estensione:
`film.mkv` e `film.mp4` produrrebbero lo stesso output, quindi il secondo diventa
`film_1.mp4`. Il limite `max_upload_mb` vale per richiesta: il frontend ne invia
una per file.

I file con estensione non ammessa vengono scartati singolarmente senza far
fallire la richiesta. I file accettati nella stessa richiesta vengono accodati in
ordine alfabetico per `original_name` (maiuscole ignorate); quelli già presenti
mantengono la loro posizione.

```json
{
  "uploaded": 2,
  "rejected": [{ "name": "note.txt", "reason": "estensione .txt non ammessa (ammesse: mp4, mkv)" }],
  "job": { "...": "JobView aggiornata" }
}
```

`409` se il job è in esecuzione. Un job già terminato che riceve nuovi file torna
in stato `pending`.

### `DELETE /api/jobs/{job_id}/files/{file_id}`

Rimuove il file dal job ed elimina sorgente, eventuale output e log. `409` se il
file è in conversione. Risponde con la `JobView` aggiornata.

### `PATCH /api/jobs/{job_id}/files/{file_id}/order`

Cambia l'ordine di conversione spostando il file nella posizione indicata
(zero-based) dell'elenco del job:

```json
{ "position": 0 }
```

`409` se il job è in esecuzione. Risponde con la `JobView` aggiornata; l'ordine
dei file nell'array `files` è quello in cui il worker avvia le conversioni.

### `GET /api/jobs/{job_id}/files/{file_id}/log`

Log di conversione del file, nello stesso formato degli script bash.

```json
{
  "file_id": "ad1c9172-...",
  "lines": [
    "2026-07-25T21:31:47Z Avvio conversione: stagione1/ep01.mp4",
    "2026-07-25T21:31:48Z Sorgente: durata 120.00s, 3000 frame stimati, 1 traccia audio",
    "2026-07-25T21:31:53Z [Codifica]  42.3% | 00:00:51 / 00:02:00 | frame 1275 | file 12.40 MB | 1234kbits/s | 2.1x | ETA 00:00:33"
  ]
}
```

Sono restituite le ultime `jobs.log_buffer_lines` righe; su disco restano tutte.

## Download

### `GET /api/jobs/{job_id}/files/{file_id}/download`

Il singolo file convertito, oppure il parziale conservato dopo uno stop. `409`
se non esiste alcun output.

### `GET /api/jobs/{job_id}/download`

Tutti i file convertiti o parziali del job, in un archivio ZIP (senza
ricompressione). Con `?files=<id>,<id>` solo quelli indicati: è la forma usata
dal frontend, così il browser scrive l'archivio su disco mentre arriva. `409` se
non c'è nulla da scaricare, `400` se un id non è valido.

### `POST /api/jobs/{job_id}/download`

Una selezione di file in ZIP.

```json
{ "file_ids": ["ad1c9172-...", "5ea0f754-..."] }
```

Con `file_ids` vuoto o assente si ottiene l'intero job.

## Eventi

### `GET /api/events`

Stream `text/event-stream`. Ogni messaggio è un JSON con campo `type`:

| `type`                | Contenuto                                                           |
| --------------------- | ------------------------------------------------------------------- |
| `job_updated`         | `job`: snapshot completo della `JobView`                            |
| `job_deleted`         | `job_id`                                                            |
| `job_status_changed`  | `job_id`, `status`                                                  |
| `file_status_changed` | `job_id`, `file_id`, `status`, `error`                              |
| `file_progress`       | `job_id`, `file_id`, `progress`, `overall_progress`                 |
| `file_log`            | `job_id`, `file_id`, `line`                                         |

`file_progress` arriva a ogni `progress_interval` ed è pensato per aggiornare le
barre senza ricostruire l'interfaccia. Un client lento può perdere eventi
intermedi: i successivi `job_updated` lo riportano allineato. Dopo una
riconnessione il frontend rilegge `GET /api/jobs`.
