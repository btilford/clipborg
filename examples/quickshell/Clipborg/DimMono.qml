import QtQuick

// ClipboardDialog's dim monospace hint line: subtext colour, `fontMono`, `fontSize - 3`.
// Internal. Everything else (text, width, wrapMode, elide) is set where it is used, so a
// block using this renders exactly as the same `Text` with these three properties inline.
Text {
    // the dialog's theme: pass `root.theme`
    property var theme

    color: theme.subtext
    font.family: theme.fontMono
    font.pixelSize: theme.fontSize - 3
}
