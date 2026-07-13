pragma Singleton

import QtQuick
import Quickshell

// Show/hide state for the dialog. It lives outside the dialog on purpose: the
// thing that toggles it (an IPC call, a bar button, a keybind) has no reference
// to the dialog itself, and a singleton is the simplest thing both can see.
Singleton {
    property bool shown: false

    function open(): void {
        shown = true;
    }
    function close(): void {
        shown = false;
    }
    function toggle(): void {
        shown = !shown;
    }
}
