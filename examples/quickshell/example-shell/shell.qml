import Quickshell
import Quickshell.Io

// Minimal quickshell config that does nothing but host the clipvault dialog.
// Run it with the module on the import path:
//
//     QML_IMPORT_PATH=/path/to/clipvault/examples/quickshell qs -p examples/quickshell/example-shell
//
// then `qs ipc call clipboard toggle` (bind that to a key).
//
// Copy the two ideas below into your own shell rather than the whole file: a
// singleton holding the shown state, and something that flips it.
ShellRoot {
    // Not `ClipboardHistory {}` directly: `import Clipvault` is a hard failure if the
    // module isn't on QML_IMPORT_PATH, and a failed import in an inlined component takes
    // the *whole* config down with it — every other window in your shell included. Inside
    // a LazyLoader, a missing module costs you the dialog and nothing else. Worth keeping
    // once this shell has a bar you care about.
    LazyLoader {
        loading: true
        source: "ClipboardHistory.qml"
    }

    IpcHandler {
        target: "clipboard"

        function toggle(): void {
            Clipboard.toggle();
        }
        function show(): void {
            Clipboard.open();
        }
        function hide(): void {
            Clipboard.close();
        }
    }
}
