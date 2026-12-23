// Ejecutar con node --test linux/src/workspace/desktop.test.js, sin sesión gráfica.
const assert = require("node:assert/strict");
const vm = require("node:vm");
const test = require("node:test");
const source = require("node:fs").readFileSync(__dirname + "/desktop.js", "utf8");

function signal() {
    return { connect(fn) { this.emit = fn; } };
}

function setup() {
    const left = { name: "HDMI", geometry: {x: 0, y: 361, width: 2560, height: 1080} };
    const main = { name: "DP", geometry: {x: 2560, y: 0, width: 2560, height: 1440} };
    const windows = [left, main, main, left].map((output, i) => ({
        normalWindow: true, minimized: i === 2, onAllDesktops: true, activities: [],
        resizeable: i !== 3, output, fullScreen: false, maximizeMode: i === 1 ? 3 : 0,
        frameGeometry: {x: output.geometry.x+10, y: 460, width: i === 3 ? 300 : 2230, height: 800},
        setMaximize(v, h) { this.maximizeMode = (v ? 1 : 0) + (h ? 2 : 0); }
    }));
    const state = {
        panels: [{ screen: 0 }, { screen: 1 }], peer: true, loaded: true, target: "",
        workspace: {
            screens: [left, main], screenOrder: [main, left], activeWindow: windows[0],
            windowList: () => windows, windowRemoved: signal(), windowAdded: signal(),
            windowActivated: signal(), screensChanged: signal(),
            sendClientToScreen(w, output) { w.output = output; },
            clientArea(option, output) { return {...output.geometry, height: output.geometry.height-50}; },
        },
        attach(name, width, height) {
            const output = { name, geometry: {x: 5120, y: 0, width, height} };
            this.workspace.screens.push(output);
            this.workspace.screenOrder.push(output);
            this.workspace.screensChanged.emit();
            return output;
        },
        detach(output) {
            this.workspace.screens = this.workspace.screens.filter(s => s !== output);
            this.workspace.screenOrder = this.workspace.screenOrder.filter(s => s !== output);
            this.workspace.screensChanged.emit();
        },
        tick(n = 1) { while (n--) this.timer.timeout.emit(); }
    };
    vm.runInNewContext(source, {
        workspace: state.workspace, shell: ":1.2", peer: ":1.3", KWin: { MaximizeArea: 2 },
        QTimer: class {
            constructor() { this.timeout = signal(); state.timer = this; }
            start(ms) { assert.equal(ms, 50); }
            stop() { state.stopped = true; }
        },
        callDBus(service, path, iface, method, ...args) {
            if (method === "Update") {
                if (!state.peer) return;
                const reply = args.pop();
                state.report = args;
                reply(state.target);
            } else if (method === "evaluateScript") {
                const [code, done] = args;
                let result = "";
                vm.runInNewContext(code, {
                    panelIds: [0, 1], panelById: id => state.panels[id],
                    screenCount: state.workspace.screens.length,
                    screenForConnector: name => state.workspace.screenOrder.findIndex(s => s.name === name),
                    print(text) { result = text + "\n"; }
                });
                done(result);
            } else {
                assert.equal(method, "unloadScript");
                assert.equal(args[0], "vano-pantalla");
                state.loaded = false;
            }
        },
    });
    return state;
}

test("giro, ventana tardía, foco y recuperación tras perder la salida", () => {
    const s = setup();
    const [browser, maximized, hidden, dialog] = s.workspace.windowList();
    const original = {...browser.frameGeometry};
    const monitor = browser.output;
    const phone = s.attach("portrait", 720, 1560);
    s.target = phone.name;
    s.tick(2);
    assert.deepEqual(s.report, ["portrait", "5120 0 720 1560", true]);
    assert.equal(s.panels[0].screen, 2);
    assert.equal(s.panels[1].screen, 1);
    assert.equal(hidden.output.name, "DP");
    assert.equal(dialog.frameGeometry.width, 300);
    assert.equal(maximized.maximizeMode, 3);
    assert.equal(browser.frameGeometry.width, 720);
    browser.frameGeometry = original;
    s.tick(6);
    assert.equal(browser.frameGeometry.width, 720);
    s.workspace.activeWindow = hidden;
    s.workspace.windowActivated.emit();
    assert.equal(s.report[2], false);
    const rotated = s.attach("landscape", 1560, 720);
    rotated.geometry.x = 5840;
    s.target = rotated.name;
    s.tick(2);
    s.detach(phone);
    assert.equal(browser.output, rotated);
    assert.equal(browser.frameGeometry.height, 670);
    maximized.maximizeMode = 0;
    s.detach(rotated);
    assert.equal(browser.output, monitor);
    assert.deepEqual({...browser.frameGeometry}, original);
    assert.equal(maximized.maximizeMode, 3);
    assert.equal(s.panels[0].screen, 0);
    s.tick(8);
    assert.equal(s.loaded, false);
});

test("salidas físicas y regiones superpuestas no reciben control", () => {
    const s = setup();
    s.target = "DP";
    s.tick();
    const phone = s.attach("phone", 720, 1560);
    phone.geometry.x = 5000;
    s.target = phone.name;
    s.tick(3);
    assert.equal(s.report[1], "");
    assert.equal(s.panels[0].screen, 0);
});

test("el script sobrevive al proceso y termina aunque falte la señal de pantallas", () => {
    const s = setup();
    s.target = s.attach("phone", 720, 1560).name;
    s.tick(2);
    s.peer = false;
    s.tick(40);
    assert.equal(s.workspace.windowList()[0].output.name, "HDMI");
    assert.equal(s.panels[0].screen, 0);
    assert.equal(s.stopped, true);
    assert.equal(s.loaded, false);
});

test("la principal reaparece después de retirar la réplica", () => {
    const s = setup();
    const original = s.workspace.screenOrder.slice();
    const phone = s.attach("phone", 720, 1560);
    s.target = phone.name;
    s.tick(2);
    s.workspace.screenOrder = [phone];
    s.workspace.screens = [phone];
    s.detach(phone);
    s.tick(16);
    s.workspace.screenOrder = original;
    s.workspace.screens = original;
    s.tick(5);
    assert.equal(s.workspace.windowList()[0].output.name, "HDMI");
    assert.equal(s.panels[0].screen, 0);
});

test("una ventana minimizada se ajusta al activarse y vuelve a su origen", () => {
    const s = setup();
    const w = s.workspace.windowList()[2];
    const rect = {...w.frameGeometry};
    const phone = s.attach("phone", 576, 1248);
    s.target = phone.name;
    s.tick(25);
    w.output = phone;
    w.minimized = false;
    s.workspace.activeWindow = w;
    s.workspace.windowActivated.emit();
    assert.equal(w.frameGeometry.width, 576);
    s.detach(phone);
    assert.equal(s.report[1], "");
    assert.equal(w.output.name, "DP");
    assert.deepEqual({...w.frameGeometry}, rect);
});

test("el mismo conector cambia de tamaño y conserva la geometría original", () => {
    const s = setup();
    const browser = s.workspace.windowList()[0];
    const original = {...browser.frameGeometry};
    const phone = s.attach("portrait", 576, 1248);
    s.target = phone.name;
    s.tick(24);
    assert.equal(browser.frameGeometry.width, 576);
    Object.assign(phone.geometry, { width: 1248, height: 576 });
    s.tick(4);
    assert.equal(browser.frameGeometry.width, 1248);
    assert.equal(browser.frameGeometry.height, 526);
    Object.assign(phone.geometry, { width: 576, height: 1248 });
    s.tick(4);
    assert.equal(browser.frameGeometry.height, 800);
    s.detach(phone);
    assert.deepEqual({...browser.frameGeometry}, original);
});
