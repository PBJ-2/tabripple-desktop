// Installed into a fresh QuickJS context. Browser results are data, not source.
((call, write) => {
    delete globalThis.__trCall;
    delete globalThis.__trWrite;
    const parse = JSON.parse;
    const stringify = JSON.stringify;
    const source = Function.call.bind(Function.prototype.toString);
    const rpc = (method, options) => {
        const reply = parse(call(method, stringify(options)));
        if (reply.error) {
            const error = new Error(`${reply.error.kind}: ${reply.error.message}`);
            error.kind = reply.error.kind;
            throw error;
        }
        return reply.result;
    };
    const target = (s) => {
        if (typeof s !== 'string' || !s.trim()) throw new TypeError('expected an element ref or CSS selector');
        return /^e\d+$/.test(s) ? {ref: s} : {selector: s};
    };
    const boundPage = (id) => {
        if (typeof id !== 'string' || !id.trim()) throw new TypeError('expected a page id');
        const op = (method, params = {}) => rpc(method, {...params, tab: id});
        const evaluate = (expr, arg, max_chars = 4000) => {
            const expression = typeof expr === 'function' ? `(${source(expr)})(${stringify(arg) ?? 'undefined'})` : expr;
            if (typeof expression !== 'string' || !expression.trim()) throw new TypeError('expected a page function or expression');
            return op('eval', {expression, max_chars});
        };
        return Object.freeze({
            id,
            goto: (url, timeout_ms) => op('goto', {url, timeout_ms}),
            url: () => op('wait', {for: 'url', value: '', timeout_ms: 1000}).url,
            back: () => op('back'),
            snapshot: (options) => op('snapshot', {max_chars: 2500, interactive: true, ...options}).text,
            read: (options) => op('read', {max_chars: 3000, link_limit: 0, ...options}),
            click: (ref, options) => op('click', {...options, ...target(ref)}),
            fill: (ref, text, options) => op('type', {...options, ...target(ref), text}),
            press: (key, ref) => op('press', {key, ...(ref === undefined ? {} : target(ref))}),
            select: (ref, value) => op('select', {...target(ref), value}),
            scroll: (direction) => op('scroll', {direction}),
            wait: (condition, value, timeout_ms) => op('wait', {for: condition, value, timeout_ms}),
            eval: (expr, arg) => {
                const result = evaluate(expr, arg);
                if (result.truncated || result.source_truncated) throw new RangeError('page eval result exceeded 4000 characters; select less or use evalChunk');
                return result.value;
            },
            evalChunk: (expr, arg, maxChars) => evaluate(expr, arg, maxChars),
            evalNext: (offset, max_chars = 4000) => op('eval', {offset, max_chars}),
            dialog: (action, text) => op('dialog', {action, text}),
            close: () => op('close'),
        });
    };
    const print = (...values) => {
        if (!write(values.map(v => typeof v === 'string' ? v : stringify(v) ?? String(v)).join(' '))) {
            throw new RangeError('printed output exceeds the limit; select less or print a chunk');
        }
    };
    Object.assign(globalThis, {
        open: (url, options) => boundPage(rpc('open', {...options, url}).tab),
        page: (id) => {
            if (id !== undefined && (typeof id !== 'string' || !id.trim())) throw new TypeError('expected a page id');
            return boundPage(rpc('current', {tab: id}).tab);
        },
        pages: () => rpc('tabs', {}).tabs,
        finish: () => rpc('workspace_close', {}),
        handoff: (message) => rpc('handoff', {message}),
        waitControl: () => rpc('wait_control', {timeout_secs: 15}),
        print,
        console: Object.freeze({log: print}),
    });
})(__trCall, __trWrite);
