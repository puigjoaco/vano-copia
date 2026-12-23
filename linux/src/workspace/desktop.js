// KWin conserva estas referencias hasta que se retire la salida de Vano.
const saved = new Map();
const originals = workspace.screens.map(s => s.name);
const primary = (workspace.screenOrder[0] || workspace.screens[0]).name;
const timer = new QTimer();
let panels = [];
let current = "";
let pending = "";
let correcting = 0;
let previousArea = "";
let closing = 0;
let waiting = 0;
let ready = false;
let dirty = false;
let panelReturned = false;
let windowsReturned = false;

function screen(name) {
    return workspace.screens.find(s => s.name === name);
}

// fake-input usa coordenadas globales. Sólo se publica una región exclusiva.
function area(output) {
    if (!output || originals.includes(output.name)) return "";
    const r = output.geometry;
    for (const other of workspace.screens) {
        if (other.name === output.name) continue;
        const b = other.geometry;
        if (b.x < r.x + r.width && r.x < b.x + b.width &&
            b.y < r.y + r.height && r.y < b.y + b.height) return "";
    }
    return [r.x, r.y, r.width, r.height].join(" ");
}

function visible(w) {
    return (w.normalWindow || w.dialog) && !w.minimized && !w.deleted &&
        (w.onAllDesktops || w.desktops.includes(workspace.currentDesktop)) &&
        (!w.activities.length || w.activities.includes(workspace.currentActivity));
}

function remember(w) {
    if (!saved.has(w) && (w.normalWindow || w.dialog) && !w.deleted && w.output) {
        const r = w.frameGeometry;
        saved.set(w, {
            name: w.output.name, mode: w.maximizeMode, full: w.fullScreen, moved: false,
            rect: { x: r.x, y: r.y, width: r.width, height: r.height }
        });
    }
}

function position(w, output, work, resized = false) {
    if (!visible(w)) return;
    remember(w);
    if (saved.has(w)) saved.get(w).moved = true;
    if (w.output !== output) workspace.sendClientToScreen(w, output);
    if (w.fullScreen || w.maximizeMode === 3) return;

    const r = w.frameGeometry;
    const preferred = resized && saved.has(w) ? saved.get(w).rect : r;
    const width = w.resizeable ? Math.min(preferred.width, work.width) : r.width;
    const height = w.resizeable ? Math.min(preferred.height, work.height) : r.height;
    const x = Math.max(work.x, Math.min(r.x, work.x + work.width - width));
    const y = Math.max(work.y, Math.min(r.y, work.y + work.height - height));
    if (x !== r.x || y !== r.y || width !== r.width || height !== r.height)
        w.frameGeometry = { x, y, width, height };
}

function fit(resized = false) {
    const output = screen(current);
    if (!area(output)) return;
    const work = workspace.clientArea(KWin.MaximizeArea, output, workspace.currentDesktop);
    workspace.windowList().forEach(w => position(w, output, work, resized));
}

function restore() {
    let done = true;
    for (const [w, before] of saved) {
        if (!before.moved || w.deleted || !originals.includes(before.name)) continue;
        const home = screen(before.name);
        if (!home) {
            done = false;
            continue;
        }
        if (w.fullScreen && !before.full) w.fullScreen = false;
        if (w.output !== home) workspace.sendClientToScreen(w, home);
        if (!before.full) {
            const mode = before.mode;
            if (w.maximizeMode && w.maximizeMode !== mode) w.setMaximize(false, false);
            if (mode !== 3) w.frameGeometry = before.rect;
            if (w.maximizeMode !== mode) w.setMaximize(!!(mode & 1), !!(mode & 2));
        } else if (!w.fullScreen) {
            w.fullScreen = true;
        }
    }
    return done;
}

function plasma(code, done) {
    callDBus(shell, "/PlasmaShell", "org.kde.PlasmaShell", "evaluateScript", code, done);
}

// Plasma puede ver el nuevo conector después de KWin. Se vuelve a consultar
// su índice, nunca se supone que coincide con el índice de workspace.screens.
function movePanels(name, done) {
    if (!panels.length) return done(true);
    plasma(`
        const output = screenForConnector(${JSON.stringify(name)});
        if (output >= 0 && output < screenCount) {
            const ids = ${JSON.stringify(panels)};
            let moved = true;
            for (const id of ids) {
                const p = panelById(id);
                if (p && p.screen !== output) p.screen = output;
                if (!p || p.screen !== output) moved = false;
            }
            if (moved) print("ok");
        }
    `, reply => done(String(reply).trim() === "ok"));
}

function returnHome() {
    if (current || pending) {
        if (!panelReturned) movePanels(primary, ok => { panelReturned = ok; });
        if (!windowsReturned || closing <= 7) windowsReturned = restore();
    } else {
        windowsReturned = panelReturned = true;
    }
}

function close() {
    if (closing) return;
    closing = 1;
    callDBus(peer, "/Vano", "app.vano.Workspace", "Update", "", "", false, () => {});
    returnHome();
}

function select(name) {
    if (closing || pending || !name || name === current || !area(screen(name))) return;
    pending = name;
    movePanels(name, ok => {
        if (closing) return;
        pending = "";
        if (!ok) return;
        current = name;
        correcting = 0;
        fit();
    });
}

function report() {
    if (closing || !ready) return;
    if (waiting) {
        dirty = true;
        return;
    }
    dirty = false;
    waiting = 1;
    const output = screen(current);
    const bounds = area(output);
    if (bounds && bounds !== previousArea) {
        previousArea = bounds;
        correcting = 0;
        fit(true);
    }
    const focus = workspace.activeWindow;
    const focused = !!(output && focus && focus.output === output);
    callDBus(peer, "/Vano", "app.vano.Workspace", "Update", current, bounds, focused,
        name => {
            waiting = 0;
            if (typeof name !== "string") return close();
            select(name);
            if (dirty) report();
        });
}

function tick() {
    if (closing) {
        // Acuses Wayland tardíos. No esperar indefinidamente a una ventana.
        if (++closing % 4 === 3) returnHome();
        if ((closing >= 8 && windowsReturned && panelReturned) || closing >= 40) {
            timer.stop();
            callDBus("org.kde.KWin", "/Scripting", "org.kde.kwin.Scripting",
                "unloadScript", "vano-pantalla");
        }
        return;
    }
    if ((!ready || waiting) && ++waiting > 30) return close();
    if (current && !screen(current)) return close();
    if (current && [2, 7, 20].includes(++correcting)) fit();
    report();
}

workspace.windowList().forEach(remember);
workspace.windowRemoved.connect(w => saved.delete(w));
workspace.windowAdded.connect(w => {
    if (closing || !visible(w)) return;
    remember(w);
    if (current) {
        correcting = 0;
        fit();
    }
});
workspace.screensChanged.connect(() => {
    if (current && !screen(current)) close();
    else report();
});
workspace.windowActivated.connect(() => {
    if (current && !closing && workspace.activeWindow) {
        const output = screen(current);
        if (area(output)) position(workspace.activeWindow, output,
            workspace.clientArea(KWin.MaximizeArea, output, workspace.currentDesktop));
    }
    report();
});
timer.timeout.connect(tick);
timer.start(50);

if (shell) {
    plasma(`
        const home = screenForConnector(${JSON.stringify(primary)});
        const ids = [];
        for (const id of panelIds) {
            if (home >= 0 && panelById(id).screen === home) ids.push(id);
        }
        print(JSON.stringify(ids));
    `, result => {
        panels = JSON.parse(result);
        ready = Array.isArray(panels) && panels.every(Number.isInteger);
        waiting = 0;
        report();
    });
} else {
    ready = true;
    report();
}
