//! `clipborg-gui`: a floating, keyboard-driven clipboard-history popup for the clipborg
//! daemon, in GPUI. Run it to summon the popup; run it again (or press Esc, or click away)
//! to dismiss it. Talks to the daemon only over `clipborg.sock`.

mod appicon;
mod command;
mod icons;
mod instance;
mod keymap;
mod media_slot;
mod model;
#[cfg(feature = "media")]
mod player;
mod popup;
mod preview;
mod settings;
mod shell;
mod theme;

use anyhow::Result;
use gpui_kit::*;

use crate::popup::{Options, Popup};
use crate::theme::GuiConfig;

const USAGE: &str = "\
usage: clipborg-gui [--config PATH] [--query TEXT] [-c CMD]... [--settings] [--window] [--no-close-on-blur]

Toggles the clipborg popup: opens it, or closes the one already open.

  --config PATH        gui.toml to read (default: $XDG_CONFIG_HOME/clipborg/gui.toml)
  --query TEXT         open with this search already typed
  -c CMD               run a : command once the history has loaded, as vim's -c
                       (repeatable; e.g. -c 'set opacity 0.6' -c '!wc -l %')
  --settings           open on the settings screen (also Ctrl-, in the popup)
  --window             open an ordinary window instead of a Wayland layer-shell overlay
  --no-close-on-blur   keep the popup open when it loses focus (debugging)
";

const SIZE: (f32, f32) = (1100., 680.);

struct Args {
    config: Option<std::path::PathBuf>,
    window: bool,
    close_on_blur: bool,
    query: Option<String>,
    settings: bool,
    commands: Vec<String>,
}

fn parse_args() -> Result<Args> {
    let mut a = Args {
        config: GuiConfig::default_path(),
        window: false,
        close_on_blur: true,
        query: None,
        settings: false,
        commands: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--config" => {
                a.config = Some(
                    it.next()
                        .ok_or_else(|| anyhow::anyhow!("--config needs a path"))?
                        .into(),
                )
            }
            "--query" => {
                a.query = Some(
                    it.next()
                        .ok_or_else(|| anyhow::anyhow!("--query needs text"))?,
                )
            }
            "--settings" => a.settings = true,
            "-c" | "--command" => a.commands.push(
                it.next()
                    .ok_or_else(|| anyhow::anyhow!("-c needs a command"))?,
            ),
            "--window" => a.window = true,
            "--no-close-on-blur" => a.close_on_blur = false,
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            other => anyhow::bail!("unknown argument {other}\n\n{USAGE}"),
        }
    }
    Ok(a)
}

/// How the popup is presented, per platform. See the crate README for the reasoning.
fn window_kind(args: &Args) -> WindowKind {
    #[cfg(target_os = "linux")]
    if !args.window && std::env::var_os("WAYLAND_DISPLAY").is_some() {
        use gpui_kit::layer_shell::*;
        // Overlay layer, no anchors = centered by the compositor, above fullscreen windows.
        // OnDemand, not Exclusive: Exclusive would also hold the keyboard, but it is what
        // locked the whole session when the QuickShell dialog failed to activate (see its
        // header comment). OnDemand gets focus on map on Hyprland and loses it on click-away,
        // which is what close-on-blur needs.
        return WindowKind::LayerShell(LayerShellOptions {
            namespace: "clipborg-gui".into(),
            layer: Layer::Overlay,
            anchor: Anchor::empty(),
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
            ..Default::default()
        });
    }
    let _ = args;
    fallback_kind()
}

/// Where layer-shell isn't available (X11, macOS, Windows, or a Wayland compositor without
/// `zwlr_layer_shell_v1`, such as GNOME).
fn fallback_kind() -> WindowKind {
    // macOS: GPUI makes PopUp a non-activating NSPanel at NSPopUpWindowLevel that joins all
    // Spaces (Spotlight's shape); the Dock icon is suppressed separately (Accessory policy).
    if cfg!(target_os = "macos") {
        return WindowKind::PopUp;
    }
    // X11 / other: NOT PopUp — on X11 GPUI makes that an override-redirect NOTIFICATION
    // window, which the window manager never gives keyboard focus, so nothing could be typed.
    // A parentless Dialog is WM-managed: floated, focused, undecorated. Staying on top is
    // then the WM's call.
    WindowKind::Dialog
}

/// `clipborg-gui --store-edit FILE --hash H [--filetype FT]`: the tail of `:edit` / `:gedit`, run after
/// the editor exits (the popup is long gone by then). Stores the file as a clip if it changed,
/// through the daemon's `insert` op — so the credential filter applies — and removes it.
fn store_edit(args: &[String]) -> Result<()> {
    let get = |flag: &str| {
        args.iter()
            .position(|a| a == flag)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let file = std::path::PathBuf::from(
        get("--store-edit").ok_or_else(|| anyhow::anyhow!("--store-edit needs a file"))?,
    );
    let base: u64 = get("--hash").and_then(|h| h.parse().ok()).unwrap_or(0);
    let text = std::fs::read_to_string(&file);
    let _ = std::fs::remove_file(&file);
    let text = text?;
    if shell::content_hash(&text) == base {
        eprintln!("clipborg: unchanged, nothing stored");
        return Ok(());
    }
    let req = clipborg_ipc::Request::Insert(clipborg_ipc::InsertReq {
        text,
        source: Some("gui-edit".into()),
        filetype: get("--filetype"),
    });
    let r: clipborg_ipc::InsertResp = clipborg_ipc::client::Client::connect()?.call(&req)?;
    match (r.entry_id, r.skipped) {
        (Some(id), _) => eprintln!("clipborg: saved as clip {id}"),
        (_, Some(why)) => {
            eprintln!("clipborg: not saved: {why}");
            // In a terminal that is about to close: leave the reason readable for a moment.
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
        _ => {}
    }
    Ok(())
}

fn main() -> Result<()> {
    let raw: Vec<String> = std::env::args().collect();
    if raw.iter().any(|a| a == "--store-edit") {
        return store_edit(&raw);
    }
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "clipborg_gui=info".into()),
        )
        .with_writer(std::io::stderr)
        .init();

    let args = parse_args()?;
    let gui_config = GuiConfig::load(args.config.as_deref())?;

    let instance = match instance::claim()? {
        instance::Launch::Toggled => return Ok(()),
        instance::Launch::Primary(i) => i,
    };

    let kind = window_kind(&args);
    let close_on_blur = args.close_on_blur;
    let query = args.query.clone();
    // The initial backdrop, from gui.toml alone (the daemon's theme only moves colours, never
    // opacity or backdrop). Later changes are applied live by the popup.
    let background = popup::window_background(&gui_config.tokens(None, &Default::default()));
    let config_path = args.config.clone();
    let open_settings = args.settings;
    let commands = args.commands.clone();

    gpui_kit::application().run(move |cx: &mut App| {
        gpui_kit::init(cx);
        // A picker, not an app: no Dock icon or menu bar on macOS. No-op elsewhere.
        cx.set_activation_policy(ActivationPolicy::Accessory);

        let size = size(px(SIZE.0), px(SIZE.1));
        let options = |kind: WindowKind, cx: &App| WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size, cx))),
            titlebar: None,
            focus: true,
            show: true,
            kind,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            app_id: Some("clipborg-gui".into()),
            window_background: background,
            // Server, not Client: with client decorations gpui-kit's Root pads the window with a
            // 20 px shadow inset and draws a 1 px window border — a white line around the
            // frame. A popup draws its own frame, and a layer surface has no server
            // decorations to receive anyway.
            window_decorations: Some(WindowDecorations::Server),
            ..Default::default()
        };
        let open = |kind: WindowKind, cx: &mut App| {
            let gui_config = gui_config.clone();
            let query = query.clone();
            let config_path = config_path.clone();
            let commands = commands.clone();
            gpui_kit::open_window(options(kind, cx), cx, move |window, cx| {
                cx.new(|cx| {
                    Popup::new(
                        gui_config,
                        Options {
                            close_on_blur,
                            query,
                            config_path,
                            open_settings,
                            commands,
                        },
                        window,
                        cx,
                    )
                })
            })
        };

        let is_layer = !matches!(kind, WindowKind::PopUp | WindowKind::Dialog);
        let opened = match open(kind, cx) {
            // A Wayland compositor without layer-shell: fall back rather than fail.
            Err(e) if is_layer => {
                tracing::warn!("layer-shell unavailable ({e:#}); opening an ordinary window");
                open(fallback_kind(), cx)
            }
            other => other,
        };
        let view = match opened {
            Ok((_, view)) => view,
            Err(e) => {
                eprintln!("clipborg-gui: cannot open window: {e:#}");
                cx.quit();
                return;
            }
        };

        // One key handler for the whole window, ahead of every widget's bindings — the shape
        // of the QML dialog's single Keys.onPressed. Keys it doesn't claim fall through to
        // the focused filter input.
        let v = view.clone();
        cx.intercept_keystrokes(move |ev, window, cx| {
            let consumed = v.update(cx, |p, cx| p.on_key(&ev.keystroke, window, cx));
            if consumed {
                cx.stop_propagation();
            }
        })
        .detach();

        // A second `clipborg-gui` = toggle = close this one (fading out, as any close does).
        let v = view.clone();
        cx.spawn(async move |cx| {
            let inst = instance;
            let toggled = cx
                .background_executor()
                .spawn(async move {
                    let r = inst.wait_for_toggle();
                    (inst, r)
                })
                .await;
            if toggled.1.is_some() {
                cx.update(|cx| v.update(cx, |p, cx| p.close(cx)));
            }
            drop(toggled.0);
        })
        .detach();
    });
    Ok(())
}
