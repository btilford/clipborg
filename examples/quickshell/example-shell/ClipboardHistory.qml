import QtQuick
import Clipvault

// The customization point. Everything host-specific goes here — where the dialog
// shows, what drives it, how it's painted — and the dialog itself stays a `git pull`
// away from upstream instead of a fork you re-diff by hand.
ClipboardDialog {
    id: dialog

    // Required: the dialog never shows or hides itself.
    shown: Clipboard.shown
    onCloseRequested: Clipboard.close()

    // Optional: which monitor. Null (the default) = the compositor's default screen.
    // On Hyprland, `import Quickshell.Hyprland` above and follow the focused monitor:
    //
    //     targetScreen: Hyprland.focusedMonitor?.screen ?? null

    // Optional: restyle. Any object with the same keys as Clipvault's Theme.qml works —
    // typically your shell's own theme singleton, so the dialog matches everything else:
    //
    //     theme: Theme
    //
    // Or override a few tokens and keep the rest of the defaults:
    theme: QtObject {
        readonly property color bg: "#11111b"
        readonly property color surface: "#1e1e2e"
        readonly property real surfaceOpacity: 0.92
        readonly property color fg: "#cdd6f4"
        readonly property color subtext: "#6c7086"
        readonly property color accent: "#f38ba8"
        readonly property int radius: 8
        readonly property int pad: 12
        readonly property int fontSize: 13
        readonly property string fontUi: "sans-serif"
        readonly property string fontMono: "monospace"
        readonly property int animMed: 200
    }

    // Optional: decoration. Each hook is instantiated with `anchors.fill` in the
    // relevant item; left null the dialog renders plain. Anything goes in here —
    // a Rectangle, a gradient, a ShaderEffect.
    highlightEffect: Component {
        Rectangle {
            radius: 4
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop {
                    position: 0.0
                    color: Qt.rgba(dialog.theme.accent.r, dialog.theme.accent.g, dialog.theme.accent.b, 0.35)
                }
                GradientStop {
                    position: 1.0
                    color: "transparent"
                }
            }
        }
    }

    // `boxEffect` fills the dialog frame (borders, glows, noise):
    //
    //     boxEffect: Component { MyEnergyBorder { thickness: 2.75 } }
    //
    // `boxUnderlay` sits below the frame — bind it to `boxItem` for reflections:
    //
    //     boxUnderlay: Component { MyReflection { sourceItem: dialog.boxItem } }
}
