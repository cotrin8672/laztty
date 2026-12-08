function installPrintableKeys(nonce, initial, shortcutNonce, initialShortcuts) {
    if (!window.chrome?.webview) return;

    const transport = window.chrome.webview;
    const post = transport.postMessage.bind(transport);
    const create = Object.create;
    const child = window !== window.top;
    const documentId = child
        ? Array.from(crypto.getRandomValues(new Uint32Array(4)), value => value.toString(16).padStart(8, '0')).join('')
        : undefined;
    const call = Function.prototype.call.bind(Function.prototype.call);
    const getter = name => {
        const read = Object.getOwnPropertyDescriptor(KeyboardEvent.prototype, name)?.get;
        return read ? call.bind(null, read) : () => undefined;
    };
    const readCode = getter('code');
    const readKey = getter('key');
    const readShift = getter('shiftKey');
    const readCtrl = getter('ctrlKey');
    const readAlt = getter('altKey');
    const readMeta = getter('metaKey');
    const readComposing = getter('isComposing');
    const readVirtualKey = getter('keyCode');
    const readRepeat = getter('repeat');
    const getModifier = call.bind(null, KeyboardEvent.prototype.getModifierState);
    const cancel = call.bind(null, Event.prototype.preventDefault);
    const stop = call.bind(null, Event.prototype.stopImmediatePropagation);
    const captured = new Set();
    const retainKey = captured.add.bind(captured);
    const releaseKey = captured.delete.bind(captured);
    const discardKeys = captured.clear.bind(captured);
    const now = Date.now.bind(Date);
    let configuration = initial;
    let shortcuts = initialShortcuts;
    let ready = !child;

    const updateShortcuts = capture => {
        if (shortcuts.inputLease !== capture.inputLease) discardKeys();
        shortcuts = capture;
    };
    transport.addEventListener('message', event => {
        const data = event.data;
        if (!data || data.document !== documentId) return;
        if (child && data.channel === 'laztty.keyboard-state') {
            configuration = data.frame.keys;
            updateShortcuts(data.frame.shortcuts);
            ready = true;
        }
        if (data?.channel === 'laztty.printable-keys' &&
                typeof data.frame?.version === 'string' && Array.isArray(data.frame.rules)) {
            configuration = data.frame;
        }
        if (data?.channel === 'laztty.shortcut-capture' &&
                typeof data.frame?.leaderUntil === 'number' && Array.isArray(data.frame.keys)) {
            updateShortcuts(data.frame);
        }
    });

    window.addEventListener('keydown', event => {
        if (!ready || !shortcuts.inputLease || !event.isTrusted || readComposing(event)) return;
        const text = readKey(event);
        const code = readCode(event);
        const shift = readShift(event);
        const superKey = readMeta(event);
        const altGr = getModifier(event, 'AltGraph');
        if ((!altGr && (readCtrl(event) || readAlt(event))) || [...text].length !== 1) return;
        const vk = readVirtualKey(event) || ({ NumpadAdd: 0x6b, NumpadSubtract: 0x6d, Numpad0: 0x60 }[code]) ||
            (code.startsWith('Key') ? code.charCodeAt(3) : 0);
        const leader = shortcuts.leaderUntil > now();
        const matchesShortcut = key => key.vk === vk && key.shift === shift && key.superKey === superKey;
        if (vk && (leader || (!altGr && shortcuts.keys.some(matchesShortcut)))) {
            const frame = create(null);
            frame.kind = 'laztty.shortcut-key';
            frame.nonce = shortcutNonce;
            frame.inputLease = shortcuts.inputLease;
            if (child) frame.document = documentId;
            frame.leaderUntil = leader ? shortcuts.leaderUntil : 0;
            frame.vk = vk;
            frame.shift = shift;
            frame.superKey = superKey;
            frame.repeat = readRepeat(event);
            if (leader) shortcuts = { ...shortcuts, leaderUntil: 0 };
            post(frame);
            cancel(event);
            stop(event);
            retainKey(code);
            return;
        }

        for (let i = 0; i < configuration.rules.length; i++) {
            const rule = configuration.rules[i];
            const matched = rule.character !== undefined
                ? rule.character === text
                : !altGr && rule.code === code && rule.shift === shift;
            if (!matched || rule.meta !== superKey) continue;

            // Keep the authentication value in a null-prototype message made
            // by this listener, and invoke the original WebView2 transport.
            const frame = create(null);
            frame.kind = 'laztty.printable-key';
            frame.nonce = nonce;
            frame.inputLease = shortcuts.inputLease;
            if (child) frame.document = documentId;
            frame.version = configuration.version;
            frame.index = rule.index;
            frame.code = code;
            frame.text = text;
            frame.shift = shift;
            frame.meta = superKey;
            frame.altGr = altGr;
            frame.vk = vk;
            frame.repeat = readRepeat(event);
            post(frame);
            cancel(event);
            stop(event);
            retainKey(code);
            return;
        }
    }, true);

    window.addEventListener('keyup', event => {
        if (event.isTrusted && releaseKey(readCode(event))) {
            cancel(event);
            stop(event);
        }
    }, true);

    if (child) {
        const frame = create(null);
        frame.kind = 'laztty.keyboard-ready';
        frame.nonce = shortcutNonce;
        frame.document = documentId;
        post(frame);
    }
}
