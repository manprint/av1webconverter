# Architettura

Un solo binario Rust: server HTTP (axum), frontend embedded, motore di
conversione che invoca `ffmpeg`/`ffprobe` come processi figli. Nessun database,
nessun servizio esterno obbligatorio.

## Moduli

| Modulo             | Ruolo                                                                 |
| ------------------ | --------------------------------------------------------------------- |
| `config`           | configurazione TOML + override da variabili d'ambiente, validazione    |
| `models`           | `Job`, `JobFile`, stati, `Progress`, progresso complessivo             |
| `store`            | persistenza: un JSON per job, scritto in modo atomico                  |
| `state`            | `AppState`: registro dei job, percorsi, mutazioni, ripristino a caldo  |
| `worker`           | esecuzione dei job: probe, codifica, remux, stati finali              |
| `ffmpeg::probe`    | `ffprobe` in JSON → durata, frame rate, frame stimati, tracce audio    |
| `ffmpeg::encode`   | righe di comando ffmpeg ed esecuzione con progresso e cancellazione    |
| `ffmpeg::progress` | parser del flusso `-progress` e formattazione delle righe di log       |
| `joblog`           | log di conversione per file: buffer circolare + append su disco        |
| `events`           | canale broadcast degli eventi verso SSE                                |
| `slack`            | notifiche via Incoming Webhook                                         |
| `auth`             | basic auth con confronto a tempo costante                              |
| `api`              | router, handler HTTP, upload, download, SSE, asset del frontend        |

## Catena di conversione

Riproduce `start_av1_docker.sh`, senza la parte SSH:

1. **`ffprobe`** → durata e `avg_frame_rate`, da cui i frame stimati, più
   geometria, tag colore e numero di tracce audio. Un sorgente senza durata
   valida o senza stream video fallisce subito.
2. **Codifica** in Matroska temporaneo con `libsvtav1`:
   `-b:v 0 -crf N -preset P -svtav1-params ... -g G -pix_fmt yuv420p10le`,
   con `G = round(fps × keyint_seconds)`, cioè 10 s di GOP a ogni frame rate,
   audio `libopus` dopo il downmix `aformat=channel_layouts=mono|stereo`, filtro
   `scale=-2:trunc(min(H\,ih)/2)*2:reset_sar=1`. Se il sorgente è HD e non
   dichiara lo spazio colore, la catena `-vf` termina con un `setparams` che
   aggiunge i tag BT.709 mancanti senza toccare i pixel; la misura VMAF mette
   gli stessi tag sul ramo di riferimento, altrimenti FFmpeg 9 convertirebbe uno
   dei due rami prima di libvmaf.
   In modalità `target_size` due passaggi (`-pass 1` / `-pass 2`) con `-b:v`
   calcolato dal target.
   Le misure dietro queste scelte (GOP, downmix, tag colore, opzioni di SVT-AV1
   escluse) sono in [qualita-codifica.md](qualita-codifica.md).
3. **Remux** in MP4 senza ricodifica: `-c copy -tag:v av01 -movflags +faststart`.
4. **Rinomina atomica** del temporaneo nella cartella di output: il file finale
   compare solo quando è completo e valido.

Un output già presente viene saltato (stato `skipped`) a meno che `overwrite` sia
attivo — come negli script di riferimento.

### Sezione H264

I job con `params.codec = "h264"` seguono `convert_h264.sh` invece della
catena AV1 (`src/ffmpeg/h264.rs`, `convert_h264` in `src/worker.rs`): dopo lo
stesso `ffprobe`, un solo passaggio `libx264` con prima traccia video, prima
traccia audio (`-ac`/`-ar` riducono a mono/stereo) o `-an`, metadati e
capitoli, `-vf` con scala automatica sopra `auto_height`, denoise se richiesto e
gli stessi tag BT.709 della catena AV1. Senza scala, un sorgente con larghezza o
altezza dispari viene ritagliato di un pixel, perché libx264 in 4:2:0 lo
rifiuterebbe. Con `level = "auto"` si passa il livello più basso che contiene
l'output: x264 da solo lo sceglie dai fotogrammi di riferimento del preset e a
1080p dichiara 5.0, che molti TV rifiutano. L'output va
in un temporaneo `.h264-<file_id>.<mp4|mkv>` e viene rinominato in
`out/<job_id>/<stem><suffix>.<container>`; niente remux, niente VMAF. Il log
riporta le righe `IN`/`OUT`/`CFG`/`size` dello script.

Il filtro usa `reset_sar=1`, disponibile nella build FFmpeg 9.1 inclusa
nell'immagine applicativa. I test end-to-end locali vengono saltati se il binario
di sistema non espone questa opzione o l'encoder `libsvtav1`.

## Progresso

ffmpeg scrive su `-progress pipe:1` blocchi `chiave=valore` chiusi da
`progress=continue|end`, con periodo `-stats_period`. Il parser replica la
funzione awk `show_progress` degli script:

- la percentuale deriva dal tempo elaborato (`out_time_us`), che non regredisce;
- quando il conteggio frame è noto, `frame / frame_totali` spesso è più avanti del
  timestamp: si prende il maggiore dei due;
- non si mostra 100% prima della fine effettiva del processo (tetto a 99,9%);
- l'ETA usa la velocità dichiarata da ffmpeg.

Il progresso del job è la media delle percentuali dei file **pesata sulla
dimensione dei sorgenti**: un file da 4 GB non vale quanto uno da 40 MB. Per un
file in corso conta la frazione su tutti i passaggi, così la barra del job non
arretra quando la percentuale riparte da zero.

## Concorrenza e ordine

Il worker di un job elabora i file con `for_each_concurrent(concurrency, …)` sullo
stream dei file nell'ordine dell'elenco del job, cioè quello di conversione. Per
default è l'ordine di caricamento; il frontend lo cambia con i pulsanti ↑/↓
(API `PATCH /api/jobs/{job_id}/files/{file_id}/order`), consentito solo a job
fermo. Con `concurrency = 1` si ottiene la sequenza richiesta: il prossimo file
parte al termine del precedente. Il valore è un default di configurazione,
modificabile per singolo job dal frontend.

Un flag atomico per job (`worker_running`) impedisce due worker sullo stesso job.

## Stop e cancellazione

Ogni job ha un canale `watch<bool>`. `stop` lo porta a `true`; il loop di lettura
di ffmpeg lo osserva in `select!`, termina il processo figlio e restituisce
`Cancelled`. I file in corso passano a `cancelled`, quelli in coda restano
`pending`; i temporanei vengono rimossi da una guardia `Drop`, quindi anche in
caso di errore o panico.

Con SIGTERM il servizio attende 3 s le richieste aperte e poi chiude comunque: lo
stream SSE di una scheda del browser non finisce mai da solo.

`DELETE` di un job richiede lo stop, attende che il worker si fermi (con un tetto
massimo, per non bloccare la richiesta HTTP) e poi rimuove sorgenti, output, log e
stato.

## Persistenza e ripristino

Lo stato di ogni job è un JSON in `data_dir/jobs/<id>.json`, scritto su file
temporaneo e poi rinominato: un'interruzione non lascia mai un JSON troncato. I
salvataggi di uno stesso job sono serializzati e leggono lo stato al momento di
scrivere, quindi con più conversioni simultanee su disco resta sempre l'ultimo.

All'avvio i job vengono ricaricati. Un job che risulta `running` non ha più il
processo ffmpeg corrispondente: i file `running` tornano `pending` con progresso
azzerato e il job torna `pending`, così l'utente può riavviarlo. Un JSON corrotto
viene segnalato e saltato, senza impedire l'avvio. I temporanei lasciati in
`data_dir/tmp` da un arresto brusco vengono rimossi.

## Eventi verso il frontend

Un canale `broadcast` alimenta `GET /api/events` (SSE). Gli snapshot completi
(`job_updated`) accompagnano i cambi di stato; il progresso viaggia su eventi
leggeri (`file_progress`) usati dal frontend per aggiornare solo le barre. Un
client lento perde eventi intermedi ma si riallinea al successivo snapshot.

## Sicurezza

- Basic auth su frontend e API, con confronto delle credenziali a tempo costante.
  `/healthz` resta libero per il probe del container.
- I nomi dei file caricati sono ripuliti e resi univoci: il percorso relativo
  degli upload di cartelle non raggiunge il filesystem, quindi non c'è path
  traversal.
- ffmpeg è invocato senza shell, con argomenti passati come vettore. I parametri
  che finiscono nella riga di comando sono comunque validati contro un alfabeto
  limitato, così un valore come `tune=5; rm -rf /` viene rifiutato in ingresso.
- Il dettaglio degli errori interni resta nei log; al client va un messaggio
  generico.

## Frontend

`src/web/{index.html,style.css,app.js}` sono inclusi nel binario con
`include_str!`: nessun asset da distribuire a parte, nessun build step JavaScript.
Vanilla JS con delega degli eventi, `EventSource` per gli aggiornamenti live e
tema chiaro/scuro via `prefers-color-scheme`.

## Test

- **Unitari** (`cargo test --lib`): parser del progresso, costruzione delle righe
  di comando ffmpeg, calcolo del bitrate a dimensione target, validazione dei
  parametri, sanificazione dei nomi, persistenza, log, auth, progresso pesato.
- **API** (`cargo test --test api`): server reale su porta effimera, senza
  conversioni — auth, validazione, ciclo di vita di job e upload, SSE.
- **End-to-end** (`cargo test --test e2e_conversion`): conversioni reali con
  ffmpeg, dall'upload al download — CRF, dimensione target, sequenzialità con
  `concurrency = 1`, stop a metà codifica, salto dell'output esistente,
  fallimento isolato di un sorgente non valido, downmix di un AC3 5.1, GOP di
  10 s a 60 fps, tag BT.709 su un HD senza tag, modello VMAF HFR a 60 fps. Se
  manca un ffmpeg con `libsvtav1` i test si autoescludono con un messaggio.
