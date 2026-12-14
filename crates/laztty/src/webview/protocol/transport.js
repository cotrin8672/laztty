function withWebView2Transport(installBridge) {
    if (window !== window.top || !window.chrome?.webview) return;

    const transport = window.chrome.webview;
    // The upstream bridge starts call IDs at zero in each document.
    const prefix = crypto.getRandomValues(new Uint32Array(4)).join('.') + '/';
    const listeners = new Map();
    const timers = new Map();
    const schedule = window.setTimeout.bind(window);
    const cancel = window.clearTimeout.bind(window);

    transport.addEventListener('message', ({ data }) => {
        if (!data || typeof data !== 'object') return;
        const listener = listeners.get(data.channel);
        if (!listener || !data.frame || typeof data.frame !== 'object') return;
        const frame = data.frame;
        if (data.channel === 'orzma') {
            if (typeof frame.reqId !== 'string' || !frame.reqId.startsWith(prefix)) return;
            const id = frame.reqId.slice(prefix.length);
            if (!timers.has(id)) return;
            cancel(timers.get(id));
            timers.delete(id);
            listener({ ...frame, reqId: id });
        } else {
            listener(frame);
        }
    });

    const previous = Object.getOwnPropertyDescriptor(window, 'cef');
    Object.defineProperty(window, 'cef', {
        configurable: true,
        value: Object.freeze({
            emit(frame) {
                if (frame.kind === 'orzma.call') {
                    if (timers.size >= 256) throw new Error('overloaded');
                    const id = frame.reqId;
                    timers.set(id, schedule(() => {
                        if (timers.delete(id)) {
                            listeners.get('orzma')({ reqId: id, ok: false, error: 'timeout: outcome unknown' });
                        }
                    }, 30000));
                    try {
                        transport.postMessage({ ...frame, reqId: prefix + id });
                    } catch (error) {
                        cancel(timers.get(id));
                        timers.delete(id);
                        throw error;
                    }
                } else {
                    transport.postMessage(frame);
                }
            },
            listen(channel, listener) {
                listeners.set(channel, listener);
            },
        }),
    });
    try {
        installBridge();
    } finally {
        // The bridge closes over the transport and does not need a global cef.
        if (previous) Object.defineProperty(window, 'cef', previous);
        else delete window.cef;
    }
}
