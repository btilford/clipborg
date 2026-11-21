import QtQuick
import Quickshell
import Quickshell.Io
import "command.js" as Cmd

// The dialog's own settings: `$XDG_CONFIG_HOME/clipborg/dialog.json`.
//
// Deliberately not gui.toml (the GPUI popup's) and not config.toml (the daemon's): this file
// belongs to the dialog alone, and nothing here is theming — the host shell themes the dialog
// through its `theme` property. Keys are the options in command.js; a key that's absent means
// "the default", so a reset removes it rather than writing the default back.
//
// FileView + JSON.parse rather than a JsonAdapter: an adapter's typed properties always hold
// a value, which loses the difference between "set to the default" and "not set", and the
// settings panel shows that difference.
//
// `pending` holds unsaved `:set` edits (null = reset to default). `values` is what the dialog
// binds to: pending over saved over defaults.
Item {
    id: store

    readonly property string path: (Quickshell.env("XDG_CONFIG_HOME") || (Quickshell.env("HOME") + "/.config")) + "/clipborg/dialog.json"

    property var saved: ({})
    property var pending: ({})
    /// Last load problem (unparseable JSON), shown by the settings panel; "" when fine.
    property string loadError: ""

    readonly property var values: {
        const out = {};
        for (const o of Cmd.OPTIONS) {
            let v = o.name in store.pending ? store.pending[o.name] : store.saved[o.name];
            if (v === undefined || v === null || Cmd.coerce(o, String(v)).error)
                v = o.def;
            out[o.name] = v;
        }
        return out;
    }
    readonly property bool dirty: {
        for (const k in store.pending) {
            const want = store.pending[k];
            const have = store.saved[k];
            if (want === null ? have !== undefined : want !== have)
                return true;
        }
        return false;
    }

    function isSet(name) {
        return (name in store.pending) ? store.pending[name] !== null : store.saved[name] !== undefined;
    }
    /// " (default)" when the value comes from the built-in default, "" when it's set.
    function origin(name) {
        return store.isSet(name) ? "" : "  (default)";
    }
    function set(name, v) {
        const p = Object.assign({}, store.pending);
        p[name] = v;
        store.pending = p;
    }
    function reset(name) {
        store.set(name, null);
    }
    function discard() {
        store.pending = ({});
    }
    /// Save `pending` into the file. Returns "" or an error message.
    function write() {
        if (store.loadError)
            return "E212: Can't write: " + store.path + " doesn't parse (" + store.loadError + ")";
        const out = Object.assign({}, store.saved);
        for (const k in store.pending) {
            if (store.pending[k] === null)
                delete out[k];
            else
                out[k] = store.pending[k];
        }
        file.setText(JSON.stringify(out, null, 2) + "\n");
        store.saved = out;
        store.pending = ({});
        return "";
    }

    function parse(text) {
        if (!text.trim().length) {
            store.saved = ({});
            store.loadError = "";
            return;
        }
        try {
            const j = JSON.parse(text);
            store.saved = (j && typeof j === "object" && !Array.isArray(j)) ? j : ({});
            store.loadError = "";
        } catch (err) {
            // keep the last good settings; refuse to overwrite a file the user is mid-edit on
            store.loadError = String(err);
        }
    }

    // Make sure the directory exists before the first `:w` — FileView writes the file, not
    // its parent. ~/.config/clipborg normally exists already (the daemon's config.toml).
    Process {
        id: mkdir
        command: ["mkdir", "-p", store.path.slice(0, store.path.lastIndexOf("/"))]
        running: true
    }

    FileView {
        id: file
        path: store.path
        watchChanges: true
        printErrors: false
        atomicWrites: true
        onFileChanged: reload()
        onLoaded: store.parse(text())
        onLoadFailed: err => {
            // no file yet = every default; that's the normal first run
            store.saved = ({});
            store.loadError = "";
        }
    }
}
