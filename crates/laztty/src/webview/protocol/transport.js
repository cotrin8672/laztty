function withWebView2Transport(installBridge) {
    if (window !== window.top || !window.chrome?.webview) return;

    const transport = window.chrome.webview;
    // The upstream bridge starts call IDs at zero in each document.
    const prefix = crypto.getRandomValues(new Uint32Array(4)).join('.') + '/';
    const listeners = new Map();

    transport.addEventListener('message', ({ data }) => {
        if (!data || typeof data !== 'object') return;
        const listener = listeners.get(data.channel);
        if (!listener || !data.frame || typeof data.frame !== 'object') return;
        const frame = data.frame;
        if (data.channel === 'orzma') {
            if (typeof frame.reqId !== 'string' || !frame.reqId.startsWith(prefix)) return;
            listener({ ...frame, reqId: frame.reqId.slice(prefix.length) });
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
                    transport.postMessage({ ...frame, reqId: prefix + frame.reqId });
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
