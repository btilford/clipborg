import QtQuick

// ClipboardDialog's body text: foreground colour, `fontUi`, `fontSize - 1` (popup list rows,
// the preview's note). Internal.
Text {
    // the dialog's theme: pass `root.theme`
    property var theme

    color: theme.fg
    font.family: theme.fontUi
    font.pixelSize: theme.fontSize - 1
}
