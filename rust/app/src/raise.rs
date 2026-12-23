//! Remettre la fenêtre devant quand on relance l'appli déjà ouverte (instance unique).
//!
//! Sous GNOME en Wayland, une appli ne peut pas passer devant d'elle-même : il lui faut le
//! jeton d'activation que le bureau donne au programme qu'il lance (`XDG_ACTIVATION_TOKEN`,
//! ou `DESKTOP_STARTUP_ID`, si l'entrée du menu a `StartupNotify=true`). C'est le second
//! lancement qui le reçoit, et le greffon d'instance unique ne transmet que les arguments :
//! le second lancement se relance donc une fois (exec, même processus) avec le jeton en
//! argument, et la fenêtre ouverte s'en sert pour passer devant.
//!
//! Lancé d'un terminal qui ne donne pas de jeton, GNOME ne la fait pas passer devant.

pub const ARG: &str = "--activation-token=";

/// Lancement de la fenêtre (sans argument) avec un jeton du bureau : se relance avec le jeton
/// en argument. Ne rend la main que s'il n'y a pas de jeton, ou si la relance échoue.
#[cfg(target_os = "linux")]
pub fn pass_token_as_argument() {
    use std::os::unix::process::CommandExt;
    let Some(token) = ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty()))
    else {
        return;
    };
    let Ok(exe) = std::env::current_exe() else { return };
    // Les variables restent : la première fenêtre s'en sert aussi (GTK les lit au démarrage).
    let _ = std::process::Command::new(exe).arg(format!("{ARG}{token}")).exec();
}

/// Jeton passé par [`pass_token_as_argument`] dans les arguments d'un lancement.
#[cfg(any(target_os = "linux", test))]
pub fn token(argv: &[String]) -> Option<&str> {
    argv.iter().find_map(|a| a.strip_prefix(ARG)).filter(|t| !t.is_empty())
}

/// Appli relancée : sa fenêtre devant (à appeler sur le fil de la fenêtre).
pub fn raise(app: &tauri::AppHandle, argv: &[String]) {
    use tauri::Manager;
    let Some(window) = app.get_webview_window("main") else { return };
    let _ = window.unminimize();
    let _ = window.show();
    #[cfg(target_os = "linux")]
    if let (Some(token), Ok(gtk_window)) = (token(argv), window.gtk_window()) {
        present_with_token(&gtk_window, token);
        return;
    }
    #[cfg(not(target_os = "linux"))]
    let _ = argv;
    let _ = window.set_focus();
}

#[cfg(target_os = "linux")]
fn present_with_token(window: &gtk::ApplicationWindow, token: &str) {
    use gtk::glib::object::ObjectExt;
    use gtk::glib::translate::ToGlibPtr;
    use gtk::prelude::{GtkWindowExt, WidgetExt};

    unsafe extern "C" {
        // libgdk-3 (GTK 3.22+), déjà chargée par la fenêtre.
        fn gdk_wayland_display_set_startup_notification_id(
            display: *mut gtk::gdk::ffi::GdkDisplay,
            startup_id: *const std::ffi::c_char,
        );
    }
    let display = WidgetExt::display(window);
    if display.type_().name() == "GdkWaylandDisplay" {
        // Le prochain « present » passe par xdg-activation avec ce jeton.
        if let Ok(id) = std::ffi::CString::new(token) {
            // SAFETY: affichage Wayland vivant (celui de la fenêtre), chaîne terminée par un zéro.
            unsafe { gdk_wayland_display_set_startup_notification_id(display.to_glib_none().0, id.as_ptr()) };
        }
    } else {
        window.set_startup_id(token); // X11 : l'heure du clic est dans le jeton
    }
    window.present();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_from_arguments() {
        let argv = |a: &[&str]| a.iter().map(|s| (*s).to_string()).collect::<Vec<_>>();
        assert_eq!(token(&argv(&["meeting-companion", "--activation-token=abc_TIME42"])), Some("abc_TIME42"));
        assert_eq!(token(&argv(&["meeting-companion"])), None);
        assert_eq!(token(&argv(&["meeting-companion", "--activation-token="])), None);
    }
}
