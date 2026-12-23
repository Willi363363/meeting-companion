//! Fonctions de bureau appelées par la page (`bridge.save`, `.copy`, `.open_external` dans
//! app.js).
//!
//! Une fenêtre d'appli n'a ni téléchargements, ni accès sûr au presse-papiers, ni
//! ouverture de liens vers le navigateur : c'est le programme qui s'en charge.

use std::path::{Path, PathBuf};

use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

/// Boîte « Enregistrer sous » du système (dans Documents) ; renvoie le chemin choisi,
/// ou rien si annulé.
#[tauri::command]
pub async fn save_file(app: AppHandle, name: String, text: String) -> Result<Option<String>, String> {
    let safe = Path::new(&name)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "export.txt".into());
    let mut dialog = app.dialog().file().set_file_name(&safe);
    if let Ok(docs) = app.path().document_dir().or_else(|_| app.path().home_dir()) {
        dialog = dialog.set_directory(docs);
    }
    // La boîte bloque jusqu'au choix : hors du fil de la fenêtre.
    let choice =
        tauri::async_runtime::spawn_blocking(move || dialog.blocking_save_file()).await.map_err(|e| e.to_string())?;
    let Some(choice) = choice else { return Ok(None) };
    let path: PathBuf = choice.into_path().map_err(|e| e.to_string())?;
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(Some(path.display().to_string()))
}

/// Presse-papiers du bureau. Linux : celui de GTK, dans le fil de la fenêtre, qui marche
/// aussi sous Wayland.
#[tauri::command]
pub fn copy_text(app: AppHandle, text: String) -> bool {
    #[cfg(target_os = "linux")]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        let queued = app.run_on_main_thread(move || {
            let clip = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
            clip.set_text(&text);
            clip.store();
            let _ = tx.send(());
        });
        queued.is_ok() && rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        use tauri_plugin_clipboard_manager::ClipboardExt;
        app.clipboard().write_text(text).is_ok()
    }
}

/// Lien ou adresse mail : ouverts par l'appli du système (navigateur, mail). Rien d'autre.
#[tauri::command]
pub fn open_external(app: AppHandle, url: String) -> bool {
    if !(url.starts_with("https://") || url.starts_with("http://") || url.starts_with("mailto:")) {
        return false;
    }
    app.opener().open_url(url, None::<&str>).is_ok()
}

/// « Arrêter et quitter » dans la question de la page à la fermeture (main.rs,
/// `confirm_close`) : l'appli quitte, l'arrêt propre se fait dans `Hub::shutdown`.
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0);
}

/// Boîte « Ouvrir » du système pour l'import d'un enregistrement (audio ou vidéo) ; le
/// chemin choisi, ou rien. La page d'une appli ne connaît pas le chemin d'un fichier
/// choisi chez elle : c'est le programme qui le demande, puis le lit sur place.
#[tauri::command]
pub async fn pick_import(app: AppHandle) -> Result<Option<String>, String> {
    let mut dialog = app.dialog().file().add_filter("Audio ou vidéo", &mc_core::importer::EXTENSIONS);
    if let Ok(dir) = app.path().home_dir() {
        dialog = dialog.set_directory(dir);
    }
    let choice =
        tauri::async_runtime::spawn_blocking(move || dialog.blocking_pick_file()).await.map_err(|e| e.to_string())?;
    match choice {
        None => Ok(None),
        Some(c) => Ok(Some(c.into_path().map_err(|e| e.to_string())?.display().to_string())),
    }
}

/// Boîte « Ouvrir » pour un document à donner à l'IA (PDF ou texte) ; le chemin choisi.
#[tauri::command]
pub async fn pick_document(app: AppHandle) -> Result<Option<String>, String> {
    let mut dialog = app.dialog().file().add_filter("PDF ou texte", &mc_core::documents::EXTENSIONS);
    if let Ok(dir) = app.path().document_dir().or_else(|_| app.path().home_dir()) {
        dialog = dialog.set_directory(dir);
    }
    let choice =
        tauri::async_runtime::spawn_blocking(move || dialog.blocking_pick_file()).await.map_err(|e| e.to_string())?;
    match choice {
        None => Ok(None),
        Some(c) => Ok(Some(c.into_path().map_err(|e| e.to_string())?.display().to_string())),
    }
}
