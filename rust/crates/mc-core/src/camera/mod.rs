//! Caméra : une boucle vidéo de toi, diffusée comme webcam quand tu t'absentes.
//!
//! - [`capture`] enregistre la webcam ou l'écran ;
//! - [`analyze`], [`build`] et [`pipeline`] en font une boucle sans raccord visible ;
//! - [`vcam`] et [`mixer`] diffusent ta webcam en direct, ou ta boucle (« Je m'absente »),
//!   dans une caméra virtuelle (v4l2loopback) ;
//! - [`doctor`] dit ce qui manque.
//!
//! Enregistrements et boucles : dossier `~/.local/share/meeting-companion/camera` (réglage `data_dir`).

pub mod analyze;
pub mod build;
pub mod capture;
pub mod doctor;
pub mod jobs;
pub mod media;
pub mod mixer;
pub mod pipeline;
pub mod vcam;
