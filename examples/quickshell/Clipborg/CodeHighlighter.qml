import QtQuick
import org.kde.syntaxhighlighting

// Syntax highlighting for the preview pane, through KDE's KSyntaxHighlighting
// (the `syntax-highlighting` / `kf6-syntax-highlighting` package).
//
// Kept in its own file and only ever reached through a Loader: an import that fails here
// fails this file alone, and the preview falls back to plain monospace text. Importing it
// from ClipboardDialog.qml directly would make the KDE module a hard dependency of the whole
// dialog.
SyntaxHighlighter {
    /// A file name to pick the language by ("x.rs", "Dockerfile"); "" = none.
    property string fileName: ""
    property bool dark: true

    definition: fileName.length ? Repository.definitionForFileName(fileName) : Repository.definitionForName("None")
    theme: Repository.defaultTheme(dark ? Repository.DarkTheme : Repository.LightTheme)
}
