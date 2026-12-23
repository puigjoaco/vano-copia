import QtQml
import org.kde.kwin 3.0 as K

// Plasma procesa los gestos globales antes de entregarlos a wl_pointer.
// Al minimizar, el puntero pasa a otra aplicación. KWin conserva la ventana.
QtObject {
    id: root
    property var viewer: null

    Component.onCompleted: {
        for (const w of K.Workspace.windows) {
            if (w.pid === VIEWER_PID && w.resourceClass === "vano" && w.normalWindow) {
                viewer = w
                break
            }
        }
        if (viewer) ready.call()
        else unload.call()
    }
    property K.DBusCall ready: K.DBusCall {
        service: "VIEWER_BUS"
        path: "/Vano"
        dbusInterface: "app.vano.Gestures"
        method: "Ready"
        arguments: [K.Workspace.desktopGridHeight === 1]
    }
    property K.DBusCall unload: K.DBusCall {
        service: "org.kde.KWin"
        path: "/Scripting"
        dbusInterface: "org.kde.kwin.Scripting"
        method: "unloadScript"
        arguments: ["VIEWER_PLUGIN"]
    }
    property Connections windows: Connections {
        target: K.Workspace
        function onWindowRemoved(w) {
            if (w === root.viewer) {
                root.viewer = null
                root.unload.call()
            }
        }
    }
    property K.SwipeGestureHandler down: K.SwipeGestureHandler {
        direction: K.SwipeGestureHandler.Direction.Down
        fingerCount: 3
        onActivated: {
            const w = root.viewer
            if (K.Workspace.desktopGridHeight !== 1 || !w || w !== K.Workspace.activeWindow) return
            if (w.fullScreen && w.minimizable) w.minimized = true
        }
    }
    property K.SwipeGestureHandler up: K.SwipeGestureHandler {
        direction: K.SwipeGestureHandler.Direction.Up
        fingerCount: 3
        onActivated: {
            const w = root.viewer
            if (K.Workspace.desktopGridHeight !== 1 || !w?.minimized) return
            if (!w.onAllDesktops && !w.desktops.includes(K.Workspace.currentDesktop)) return
            if (w.activities.length && !w.activities.includes(K.Workspace.currentActivity)) return
            w.minimized = false
            w.fullScreen = true
            K.Workspace.activeWindow = w
        }
    }
}
