import QtQuick
import QtMultimedia

// The preview's video / audio player. Loaded through a Loader (like CodeHighlighter.qml) so a
// system without the QtMultimedia QML module still loads the dialog: the Loader goes to
// Error and the preview simply has no player.
//
// Never starts by itself: `source` only loads the media; playing is `togglePlay()`, which the
// dialog calls on Space (or `:play`). Keys are the GPUI popup's: Space play/pause, ←/→ seek
// 5 s, m mute.
Item {
    id: player

    property url source: ""
    // set by the dialog: play as soon as the source is ready (the user already pressed Space)
    property bool playWhenReady: false
    property var theme
    readonly property bool playing: mp.playbackState === MediaPlayer.PlayingState
    // Space was pressed and the source isn't ready to play yet (and hasn't failed)
    readonly property bool loading: player.playWhenReady && mp.error === MediaPlayer.NoError
    // ran to the end; `togglePlay()` starts it over
    readonly property bool ended: mp.mediaStatus === MediaPlayer.EndOfMedia
    readonly property bool hasVideo: mp.hasVideo
    readonly property string error: mp.errorString

    implicitHeight: (mp.hasVideo ? video.height : 0) + bar.height + 6

    function togglePlay() {
        if (player.playing)
            mp.pause();
        else
            mp.play();
    }
    function seek(ms) {
        if (mp.seekable)
            mp.position = Math.max(0, Math.min(mp.duration, mp.position + ms));
    }
    function toggleMute() {
        audio.muted = !audio.muted;
    }
    function stop() {
        mp.stop();
    }

    function fmt(ms) {
        const s = Math.max(0, Math.floor(ms / 1000));
        const m = Math.floor(s / 60);
        return m + ":" + String(s % 60).padStart(2, "0");
    }

    MediaPlayer {
        id: mp
        source: player.source
        audioOutput: AudioOutput {
            id: audio
        }
        videoOutput: video
        // A backend can report an error without reaching InvalidMedia: drop the pending start
        // too, or the hint stays hidden and a later LoadedMedia would start it by surprise.
        onErrorOccurred: function (error, errorString) {
            player.playWhenReady = false;
        }
        onMediaStatusChanged: {
            // a source that can't play must not leave a start pending for the next one
            if (mediaStatus === MediaPlayer.InvalidMedia)
                player.playWhenReady = false;
            if (player.playWhenReady && (mediaStatus === MediaPlayer.LoadedMedia || mediaStatus === MediaPlayer.BufferedMedia)) {
                player.playWhenReady = false;
                mp.play();
            }
        }
    }
    // a new source: stop the old one, and never carry a pending start over to it
    onSourceChanged: {
        player.playWhenReady = false;
        mp.stop();
    }

    VideoOutput {
        id: video
        visible: mp.hasVideo
        width: parent.width
        // 16:9 until the stream says otherwise, never more than the width allows
        height: visible ? Math.round(width * (sourceRect.width > 0 ? sourceRect.height / sourceRect.width : 9 / 16)) : 0
        fillMode: VideoOutput.PreserveAspectFit
    }

    Item {
        id: bar
        anchors.top: video.bottom
        anchors.topMargin: 4
        width: parent.width
        height: label.implicitHeight + 6
        Rectangle {
            id: track
            width: parent.width
            height: 3
            radius: 1.5
            color: player.theme ? Qt.rgba(player.theme.subtext.r, player.theme.subtext.g, player.theme.subtext.b, 0.35) : "#555"
            Rectangle {
                width: mp.duration > 0 ? parent.width * mp.position / mp.duration : 0
                height: parent.height
                radius: parent.radius
                color: player.theme ? player.theme.accent : "#f38ba8"
            }
        }
        Text {
            id: label
            anchors.top: track.bottom
            anchors.topMargin: 3
            width: parent.width
            elide: Text.ElideRight
            color: player.theme ? player.theme.subtext : "#aaa"
            font.family: player.theme ? player.theme.fontUi : "sans-serif"
            font.pixelSize: player.theme ? Math.max(12, player.theme.fontSize - 2) : 12
            text: (player.error ? "⚠ " + player.error + "  ·  " : "")
                + (player.playing ? "⏸ " : "▶ ") + player.fmt(mp.position) + " / " + player.fmt(mp.duration)
                + (audio.muted ? "  ·  muted" : "")
                + "  ·  Space play/pause · ←/→ seek · m mute"
        }
    }
}
