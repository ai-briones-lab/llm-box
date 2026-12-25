// SPDX-License-Identifier: GPL-3.0-or-later
//! llm-box-web's page in a window of its own, drawn by the system's WebKitGTK: no browser needed.
//! The server stays the one of web.sh; this only shows it.
//!   llm-box-app [ADDRESS]     default http://127.0.0.1:9932

use std::{cell::Cell, rc::Rc, time::Duration};

use gtk::{gdk, gio, glib, prelude::*};
use webkit6::{
    CookieAcceptPolicy, CookiePersistentStorage, LoadEvent, NavigationPolicyDecision,
    NavigationType, NetworkSession, PolicyDecisionType, SecurityOrigin, WebContext, WebView,
    prelude::*,
};

const ID: &str = "io.github.ai_briones_lab.llmbox";
/// The window's title until the page gives its own.
const OPENING: &str = "llm-box: opening";
const DEFAULT_URL: &str = "http://127.0.0.1:9932";

/// Shown while the server does not answer; the window tries again by itself.
const WAITING: &str = "<!doctype html><meta charset=utf-8><title>llm-box: waiting</title>
<style>:root{color-scheme:light dark}body{font:16px system-ui;display:grid;place-content:center;height:90vh;text-align:center}</style>
<h1>llm-box does not answer</h1><p>This window opens the page as soon as it does.</p>
<p>To start it: <code>sudo systemctl start llama llm-box-web</code></p>";

/// Scheme, host and port of an http(s) address; None for anything else.
fn origin(uri: &str) -> Option<(String, String, i32)> {
    let u = glib::Uri::parse(uri, glib::UriFlags::SCHEME_NORMALIZE).ok()?;
    let scheme = u.scheme().to_string();
    if scheme != "http" && scheme != "https" {
        return None;
    }
    Some((scheme, u.host()?.to_lowercase(), u.port()))
}

/// A link that leaves llm-box goes to the usual browser.
fn open_outside(window: &gtk::ApplicationWindow, uri: &str) {
    if origin(uri).is_some() {
        gtk::UriLauncher::new(uri).launch(Some(window), gio::Cancellable::NONE, |r| {
            if let Err(e) = r {
                eprintln!("llm-box-app: {e}");
            }
        });
    }
}

/// GTK 4 alone does not follow GNOME's dark style; the page does as GTK does.
fn follow_dark_style() {
    const SCHEMA: &str = "org.gnome.desktop.interface";
    let known = gio::SettingsSchemaSource::default()
        .and_then(|s| s.lookup(SCHEMA, true))
        .is_some_and(|s| s.has_key("color-scheme"));
    let (true, Some(gtk_settings)) = (known, gtk::Settings::default()) else {
        return;
    };
    let gnome = gio::Settings::new(SCHEMA);
    let apply = move |s: &gio::Settings| {
        gtk_settings
            .set_gtk_application_prefer_dark_theme(s.string("color-scheme") == "prefer-dark");
    };
    apply(&gnome);
    gnome.connect_changed(Some("color-scheme"), move |s, _| apply(s));
    // Kept for as long as the program runs: dropped, it would stop following.
    std::mem::forget(gnome);
}

fn build(app: &gtk::Application, url: &str) {
    let data = glib::user_data_dir().join("llm-box-app");
    let cache = glib::user_cache_dir().join("llm-box-app");
    let session = NetworkSession::new(data.to_str(), cache.to_str());
    if let Some(cookies) = session.cookie_manager() {
        // Stays signed in, as a browser does.
        cookies.set_accept_policy(CookieAcceptPolicy::NoThirdParty);
        if let Some(file) = data.join("cookies.sqlite").to_str() {
            cookies.set_persistent_storage(file, CookiePersistentStorage::Sqlite);
        }
    }
    // The page's bell may show notifications here without asking: they are the reason to have
    // it on. No other site gets them.
    let context = WebContext::new();
    let allowed = SecurityOrigin::for_uri(url);
    context.connect_initialize_notification_permissions(move |context| {
        context.initialize_notification_permissions(&[&allowed], &[]);
    });
    let view = WebView::builder()
        .network_session(&session)
        .web_context(&context)
        .build();
    let window = gtk::ApplicationWindow::builder()
        .application(app)
        .title(OPENING)
        .icon_name(ID)
        .default_width(1280)
        .default_height(820)
        .child(&view)
        .build();

    view.connect_title_notify(glib::clone!(
        #[weak]
        window,
        move |view| {
            let title = view.title().filter(|t| !t.is_empty());
            window.set_title(Some(title.as_deref().unwrap_or(OPENING)));
        }
    ));

    // A click on a notification brings the window to the front.
    view.connect_show_notification(glib::clone!(
        #[weak]
        window,
        #[upgrade_or]
        false,
        move |_, notification| {
            notification.connect_clicked(glib::clone!(
                #[weak]
                window,
                move |_| window.present()
            ));
            false // WebKit shows it
        }
    ));

    let home = origin(url);
    view.connect_decide_policy(glib::clone!(
        #[weak]
        window,
        #[upgrade_or]
        false,
        move |_, decision, kind| {
            let Some(nav) = decision.downcast_ref::<NavigationPolicyDecision>() else {
                return false;
            };
            let Some(mut action) = nav.navigation_action() else {
                return false;
            };
            let uri = action.request().and_then(|r| r.uri()).unwrap_or_default();
            if kind == PolicyDecisionType::NewWindowAction {
                // The preview shows pages the agent wrote: they open nothing without a click.
                if action.is_user_gesture() {
                    open_outside(&window, &uri);
                }
            } else if action.navigation_type() == NavigationType::LinkClicked
                && origin(&uri).is_some()
                && origin(&uri) != home
            {
                open_outside(&window, &uri);
            } else {
                return false;
            }
            decision.ignore();
            true
        }
    ));

    // While the server is down: say so, and try again every two seconds.
    let waiting = Rc::new(Cell::new(false)); // the notice is on screen
    let notice_loading = Rc::new(Cell::new(false));
    let retry_due = Rc::new(Cell::new(false));
    let target = url.to_string();
    view.connect_load_failed(glib::clone!(
        #[strong]
        waiting,
        #[strong]
        notice_loading,
        move |view, _, uri, error| {
            // Cancelled: a newer load replaced this one, or the link went to the browser.
            if error.matches(webkit6::NetworkError::Cancelled)
                || error.matches(webkit6::PolicyError::FrameLoadInterruptedByPolicyChange)
            {
                return false;
            }
            if !waiting.replace(true) {
                notice_loading.set(true);
                view.load_alternate_html(WAITING, uri, None);
            }
            if !retry_due.replace(true) {
                glib::timeout_add_local_once(
                    Duration::from_secs(2),
                    glib::clone!(
                        #[weak]
                        view,
                        #[strong]
                        retry_due,
                        #[strong]
                        target,
                        move || {
                            retry_due.set(false);
                            view.load_uri(&target);
                        }
                    ),
                );
            }
            true
        }
    ));
    view.connect_load_changed(move |_, event| {
        if event == LoadEvent::Committed && !notice_loading.replace(false) {
            waiting.set(false);
        }
    });

    // Ctrl+R and F5 reload; Ctrl with +, - and 0 change the size.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    keys.connect_key_pressed(glib::clone!(
        #[weak]
        view,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_, key, _, mods| {
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            match key {
                gdk::Key::F5 => view.reload(),
                gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add if ctrl => {
                    view.set_zoom_level((view.zoom_level() + 0.1).min(3.0))
                }
                gdk::Key::minus | gdk::Key::KP_Subtract if ctrl => {
                    view.set_zoom_level((view.zoom_level() - 0.1).max(0.5))
                }
                gdk::Key::_0 | gdk::Key::KP_0 if ctrl => view.set_zoom_level(1.0),
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        }
    ));
    window.add_controller(keys);

    view.load_uri(url);
    window.present();
}

fn main() -> glib::ExitCode {
    let url = std::env::args()
        .nth(1)
        .unwrap_or_else(|| DEFAULT_URL.into());
    if origin(&url).is_none() {
        eprintln!("Usage: llm-box-app [http://ADDRESS:PORT]   (default {DEFAULT_URL})");
        return glib::ExitCode::FAILURE;
    }
    let app = gtk::Application::builder().application_id(ID).build();
    // Started a second time, it brings the open window to the front.
    app.connect_startup(|_| follow_dark_style());
    app.connect_activate(move |app| match app.active_window() {
        Some(w) => w.present(),
        None => build(app, &url),
    });
    app.run_with_args::<&str>(&[])
}

#[cfg(test)]
mod tests {
    use super::origin;

    #[test]
    fn only_this_server_is_home() {
        let home = origin("http://127.0.0.1:9932");
        assert_eq!(origin("http://127.0.0.1:9932/view/t/p/a.html"), home);
        assert_ne!(origin("http://127.0.0.1:9931/"), home);
        assert_ne!(origin("http://127.0.0.1:9932@evil.test/"), home);
        assert_eq!(origin("file:///etc/passwd"), None);
        assert_eq!(origin("javascript:alert(1)"), None);
    }
}
