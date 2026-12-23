//! Meeting Companion (Tauri 2) : la page (`rust/app/ui/`) dans une fenêtre, et le moteur
//! en Rust.
//!
//! La page est servie par un protocole propre à l'appli (`app://localhost/` ;
//! `http://app.localhost/` sous Windows) avec les mêmes chemins qu'avant (`/static/…`) :
//! la page n'a pas à changer. Elle parle au moteur par l'IPC de Tauri (voir `transport`
//! dans app.js) : plus de serveur local, de port ni de jeton.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod bench;
mod bridge;
mod cli;
mod graphics;
mod hub;
mod raise;

use std::borrow::Cow;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use tauri::http::{Response, StatusCode, header};
use tauri::ipc::Channel;
use tauri::{Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use hub::Hub;

const TITLE: &str = "Meeting Companion";

/// Fermeture pendant un travail (boîte du système, en secours).
const QUIT_TITLE: &str = "Quitter Meeting Companion ?";
const QUIT_WHILE_BUSY: &str = "En cours : {what}. Tout sera arrêté ; ce qui est déjà transcrit ou \
                               enregistré est conservé.";

/// La page s'abonne aux événements du moteur (au chargement, et à chaque rechargement).
#[tauri::command]
fn connect(hub: State<'_, Arc<Hub>>, channel: Channel<Value>) {
    hub.connect(channel);
}

/// Une commande de la page, mise dans la file du hub. Commande synchrone : Tauri l'exécute
/// sur le fil principal dans l'ordre de l'IPC, donc les commandes gardent l'ordre où la
/// page les envoie ; le travail se fait ensuite dans le fil de la file (`Hub::submit`).
#[tauri::command]
fn send(app: tauri::AppHandle, hub: State<'_, Arc<Hub>>, msg: Value) {
    bench::on_command(msg.get("cmd").and_then(Value::as_str).unwrap_or_default(), &app);
    hub.submit(msg);
}

/// Fermer la fenêtre pendant un enregistrement, une synthèse, une retranscription, la
/// préparation d'une boucle ou la diffusion lancée d'ici : confirmation d'abord, avec ce
/// qui serait arrêté. Sans rien en cours, ça ferme tout de suite.
///
/// La question est posée par la page, dans le style de l'appli (« Arrêter et quitter »
/// appelle `bridge::quit_app`). Sans page pour répondre, boîte du système.
fn confirm_close(window: &tauri::Window, api: &tauri::CloseRequestApi) {
    // Une seule question à la fois (plusieurs clics sur la croix).
    static ASKING: AtomicBool = AtomicBool::new(false);
    let Some(hub) = window.try_state::<Arc<Hub>>() else { return };
    let Some(what) = hub.busy_reason() else { return };
    api.prevent_close();
    if hub.ask_quit(&what) {
        return;
    }
    if ASKING.swap(true, Ordering::SeqCst) {
        return;
    }
    let app = window.app_handle().clone();
    window
        .dialog()
        .message(QUIT_WHILE_BUSY.replace("{what}", &what))
        .title(QUIT_TITLE)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom("Arrêter et quitter".into(), "Annuler".into()))
        .parent(window)
        .show(move |quit| {
            ASKING.store(false, Ordering::SeqCst);
            if quit {
                app.exit(0); // RunEvent::Exit : arrêt propre (Hub::shutdown)
            }
        });
}

/// `%20` → espace… (noms de fichiers dans les adresses).
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        if b[i] == b'%'
            && let (Some(h), Some(l)) = (b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c)))
        {
            out.push((h * 16 + l) as u8);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Morceau demandé (`bytes=a-b`, ou `bytes=a-` jusqu'à la fin) d'un fichier de `len`
/// octets. None : pas de demande de morceau (ou illisible) → le fichier entier.
///
/// L'aperçu des boucles, lui, charge le fichier entier par `fetch` (camera.js) : le lecteur
/// vidéo de WebKitGTK (GStreamer) ne lit pas les adresses `app://`.
fn byte_span(range: Option<&str>, len: u64) -> Option<(u64, u64)> {
    let (a, b) = range?.strip_prefix("bytes=")?.split_once('-')?;
    let start: u64 = a.trim().parse().ok()?;
    if start >= len {
        return None;
    }
    let end = if b.trim().is_empty() { len - 1 } else { b.trim().parse::<u64>().ok()?.min(len - 1) };
    (start <= end).then_some((start, end))
}

/// Octets `start..=end` d'un fichier, sans lire le reste.
fn read_span(path: &std::path::Path, start: u64, end: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    file.seek(SeekFrom::Start(start))?;
    let mut buf = vec![0; usize::try_from(end - start + 1).unwrap_or(0)];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// `/camera/x` : aperçus et boucles de l'onglet Caméra (seulement le dossier des boucles).
/// Les vidéos sont lues par morceaux (`Range`) : le lecteur peut avancer dans la boucle, et
/// seul le morceau demandé est lu sur le disque.
fn camera_file(app: &tauri::AppHandle, name: &str, range: Option<&str>) -> Response<Cow<'static, [u8]>> {
    let not_found =
        || Response::builder().status(StatusCode::NOT_FOUND).body(Cow::Borrowed(&b"introuvable"[..])).unwrap();
    let hub = app.state::<Arc<Hub>>();
    let Some(path) = hub.camera.file_path(&percent_decode(name)) else { return not_found() };
    let Ok(len) = std::fs::metadata(&path).map(|m| m.len()) else { return not_found() };
    let mime = match path.extension().and_then(|e| e.to_str()) {
        Some("png") => "image/png",
        Some("jpg") => "image/jpeg",
        _ => "video/mp4",
    };
    let builder = Response::builder()
        .header(header::CONTENT_TYPE, mime)
        .header(header::CACHE_CONTROL, "no-cache")
        .header(header::ACCEPT_RANGES, "bytes");
    match byte_span(range, len) {
        Some((a, b)) => match read_span(&path, a, b) {
            Ok(data) => builder
                .status(StatusCode::PARTIAL_CONTENT)
                .header(header::CONTENT_RANGE, format!("bytes {a}-{b}/{len}"))
                .body(Cow::Owned(data))
                .unwrap(),
            Err(_) => not_found(),
        },
        None => match std::fs::read(&path) {
            Ok(data) => builder.body(Cow::Owned(data)).unwrap(),
            Err(_) => not_found(),
        },
    }
}

/// `/` → la page ; `/static/x` → x. Les fichiers de `rust/app/ui/`, embarqués.
fn page_file(app: &tauri::AppHandle, path: &str) -> Response<Cow<'static, [u8]>> {
    let name = match path {
        "/" | "" => "index.html",
        p => p.strip_prefix("/static/").unwrap_or(p.trim_start_matches('/')),
    };
    match app.asset_resolver().get(name.to_string()) {
        Some(asset) => Response::builder()
            .header(header::CONTENT_TYPE, asset.mime_type)
            .header(header::CACHE_CONTROL, "no-store")
            .body(Cow::Owned(asset.bytes))
            .unwrap(),
        None => Response::builder().status(StatusCode::NOT_FOUND).body(Cow::Borrowed(&b"introuvable"[..])).unwrap(),
    }
}

/// Windows : l'appli n'a pas de console à elle (pas de fenêtre noire au lancement) ;
/// lancée depuis un terminal avec une commande, elle écrit dans celui-ci.
fn attach_console() {
    #[cfg(windows)]
    {
        unsafe extern "system" {
            fn AttachConsole(process: u32) -> i32;
        }
        // ATTACH_PARENT_PROCESS : la console du terminal qui a lancé meeting-companion, s'il y en a une.
        unsafe {
            AttachConsole(u32::MAX);
        }
    }
}

fn main() {
    // Ligne de commande (away, back, diagnostic…) et mélangeur de la caméra : sans fenêtre.
    let argv: Vec<String> = std::env::args().collect();
    // Lancé par le bureau avec un jeton d'activation : on le passe en argument (raise.rs).
    #[cfg(target_os = "linux")]
    if argv.len() == 1 {
        raise::pass_token_as_argument();
    }
    if argv.len() > 1 {
        attach_console();
    }
    if let cli::Run::Exit(code) = cli::run(&argv) {
        std::process::exit(code);
    }
    graphics::tune();
    let cfg = match mc_core::config::Config::load() {
        Ok(cfg) => cfg,
        Err(e) => {
            eprintln!("Réglages illisibles : {e}");
            std::process::exit(1);
        }
    };
    // Une seule appli à la fois (icône cliquée deux fois, `meeting-companion` tapé alors qu'elle est
    // ouverte) : le second lancement remet la fenêtre ouverte devant et quitte, sans rien
    // créer (le hub naît dans `setup`, qui ne tourne pas pour lui). Le greffon passe en
    // premier. Les commandes du terminal et le mélangeur de la caméra ne sont pas concernés :
    // ils sont traités plus haut (cli::run), sans Tauri.
    let builder = tauri::Builder::default().plugin(tauri_plugin_single_instance::init(|app, argv, _cwd| {
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || raise::raise(&handle, &argv));
    }));
    // Presse-papiers : greffon officiel hors Linux ; sous Linux, celui de GTK (bridge.rs).
    #[cfg(not(target_os = "linux"))]
    let builder = builder.plugin(tauri_plugin_clipboard_manager::init());
    builder
        // Lu hors du fil de la fenêtre : une vidéo de boucle fait plusieurs dizaines de Mo.
        .register_asynchronous_uri_scheme_protocol("app", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let path = request.uri().path().to_string();
            let range = request.headers().get(header::RANGE).and_then(|v| v.to_str().ok()).map(str::to_owned);
            std::thread::spawn(move || {
                let response = match path.strip_prefix("/camera/") {
                    Some(name) => camera_file(&app, name, range.as_deref()),
                    None => page_file(&app, &path),
                };
                responder.respond(response);
            });
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            connect,
            send,
            bridge::save_file,
            bridge::copy_text,
            bridge::open_external,
            bridge::pick_import,
            bridge::pick_document,
            bridge::quit_app
        ])
        .on_window_event(|window, event| {
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                confirm_close(window, api);
            }
        })
        .setup(move |app| {
            app.manage(Hub::new(cfg));
            let url = if cfg!(windows) { "http://app.localhost/" } else { "app://localhost/" };
            WebviewWindowBuilder::new(app, "main", WebviewUrl::CustomProtocol(url.parse().unwrap()))
                .title(TITLE)
                .inner_size(1280.0, 820.0)
                .min_inner_size(760.0, 520.0)
                // Taille du texte (Ctrl + / Ctrl −) : gérée et mémorisée par la page (app.js).
                .zoom_hotkeys_enabled(false)
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("Meeting Companion n'a pas pu démarrer")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event
                && let Some(hub) = app.try_state::<Arc<Hub>>()
            {
                hub.shutdown(); // synthèse en cours : abandon
            }
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_follow_the_request() {
        assert_eq!(byte_span(None, 100), None);
        assert_eq!(byte_span(Some("bytes=0-"), 100), Some((0, 99)));
        assert_eq!(byte_span(Some("bytes=10-19"), 100), Some((10, 19)));
        assert_eq!(byte_span(Some("bytes=90-500"), 100), Some((90, 99)));
        assert_eq!(byte_span(Some("bytes=100-"), 100), None);
        assert_eq!(byte_span(Some("bytes=20-10"), 100), None);
        assert_eq!(byte_span(Some("octets=0-"), 100), None);
        // Demande ouverte d'une grosse vidéo : jusqu'à la fin (sinon écran noir).
        assert_eq!(byte_span(Some("bytes=5-"), 50 << 20), Some((5, (50 << 20) - 1)));
    }

    #[test]
    fn reads_only_the_span() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("boucle.loop.mp4");
        std::fs::write(&path, (0..=255u8).collect::<Vec<_>>()).unwrap();
        assert_eq!(read_span(&path, 10, 13).unwrap(), vec![10, 11, 12, 13]);
        assert!(read_span(&path, 250, 300).is_err());
    }
}
