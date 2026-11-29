pragma Singleton

import QtQuick

// Default design tokens for ClipboardDialog. Deliberately dependency-free: no
// palette files, no shaders, no host shell.
//
// To restyle, don't edit this — pass your own object to `ClipboardDialog.theme`.
// Anything exposing these keys works, including a shell's existing Theme
// singleton (that is how the dotfiles wrapper feeds it a wallust palette).
QtObject {
    readonly property color bg: "#11111b"
    readonly property color surface: "#1e1e2e"
    /// Alpha of the dialog frame — < 1 needs a compositor blur rule to look right.
    readonly property real surfaceOpacity: 0.92
    readonly property color fg: "#cdd6f4"
    /// >= 4.5:1 (WCAG AA) on bg and surface; keep that if you override it.
    readonly property color subtext: "#9399b2"
    readonly property color accent: "#89b4fa"

    readonly property int radius: 8
    readonly property int pad: 12
    readonly property int fontSize: 13
    readonly property string fontUi: "sans-serif"
    readonly property string fontMono: "monospace"

    /// Backdrop fade, in ms.
    readonly property int animMed: 200
}
