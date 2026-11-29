import QtQuick

// ClipboardDialog's elided monospace metadata line (the preview's app / window / source /
// times rows): subtext colour, `fontMono`, `fontSize - 2` (min 12px), `elide: ElideRight`. Internal.
Text {
    // the dialog's theme: pass `root.theme`
    property var theme

    color: theme.subtext
    font.family: theme.fontMono
    font.pixelSize: Math.max(12, theme.fontSize - 2)
    elide: Text.ElideRight
}
