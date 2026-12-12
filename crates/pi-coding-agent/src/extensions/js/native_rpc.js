// JSON-RPC 2.0 over newline-delimited JSON for native extensions (docs/extensions/native-protocol.md).
import { Buffer } from "node:buffer";

export const CANCELLED = -32800;
export const RPC_LINE_BYTES = 8 * 1024 * 1024;
const IN_FLIGHT_LIMIT = 32;
const INCOMING_BYTES = 2 * RPC_LINE_BYTES;

export function rpcError(code, message, data) {
	return Object.assign(new Error(message), { rpcCode: code, rpcData: data });
}

function messageOf(error) {
	return error instanceof Error ? error.message : String(error);
}

/** Discard an oversize line through its newline. Return false from `onOverflow` to stop reading. */
export function readLines(stream, onLine, { maxBytes, onOverflow }) {
	let buffer;
	let length = 0;
	let discarding = false;
	let stopped = false;
	const emit = (chunk, start, end) => {
		const textEnd = end > start && chunk[end - 1] === 13 ? end - 1 : end;
		onLine(chunk.toString("utf8", start, textEnd), end - start);
	};
	stream.on("data", (data) => {
		const chunk = Buffer.isBuffer(data) ? data : Buffer.from(data);
		for (let start = 0; start < chunk.length && !stopped;) {
			const newline = chunk.indexOf(10, start);
			const end = newline < 0 ? chunk.length : newline;
			const needed = length + end - start;
			if (!discarding && needed > maxBytes) {
				buffer = undefined;
				length = 0;
				discarding = true;
				stopped = onOverflow() === false;
			}
			if (!discarding) {
				if (newline >= 0 && length === 0) {
					emit(chunk, start, end);
				} else {
					if (needed > (buffer?.length ?? 0)) {
						const grown = Buffer.alloc(Math.min(maxBytes, Math.max(4096, needed, 2 * (buffer?.length ?? 0))));
						buffer?.copy(grown, 0, 0, length);
						buffer = grown;
					}
					chunk.copy(buffer, length, start, end);
					length = needed;
					if (newline >= 0) {
						emit(buffer, 0, length);
						buffer = undefined;
						length = 0;
					}
				}
			}
			if (newline >= 0) discarding = false;
			start = end + 1;
		}
	});
	stream.on("end", () => {
		if (length) emit(buffer, 0, length);
		buffer = undefined;
		length = 0;
	});
}

/** One side of the connection: `handlers` serve the other side's requests and notifications. */
export function createPeer({ write, handlers, log, authorize, timeoutFor, onTransportFailure }) {
	let nextId = 1;
	let closed;
	const pending = new Map();
	const incoming = new Map();
	const notifications = new Set();
	let incomingBytes = 0;
	let notificationOverflow = false;
	const failTransport = (error) => {
		close(error);
		onTransportFailure?.(error);
		return error;
	};
	const send = (message) => {
		if (closed) return closed;
		let text;
		try {
			text = `${JSON.stringify({ jsonrpc: "2.0", ...message })}\n`;
		} catch (error) {
			return rpcError(-32603, `Could not serialize native RPC message: ${messageOf(error)}`);
		}
		const bytes = text.length > RPC_LINE_BYTES + 1 ? text.length : Buffer.byteLength(text);
		if (bytes > RPC_LINE_BYTES + 1) return rpcError(-32603, `Native RPC line exceeds ${RPC_LINE_BYTES} bytes`);
		try {
			write(text, bytes);
		} catch (error) {
			return failTransport(error);
		}
	};
	const respond = (message) => {
		const error = send(message);
		if (!error || closed) return;
		const fallbackError = send({ id: message.id, error: { code: -32603, message: messageOf(error) } });
		if (fallbackError && !closed) failTransport(fallbackError);
	};

	const settle = (id, result, error) => {
		const entry = pending.get(id);
		if (!entry) return;
		pending.delete(id);
		for (const cleanup of entry.cleanup) cleanup();
		if (error) entry.reject(error);
		else entry.resolve(result);
	};

	/** Options: `timeout` (ms), `signal` (sends `$/cancelRequest`), `abortTimeout` and `abortMessage`. */
	const request = (method, params, options = {}) => {
		if (closed) return Promise.reject(closed);
		const limit = method === "shutdown" ? IN_FLIGHT_LIMIT + 1 : IN_FLIGHT_LIMIT;
		if (pending.size >= limit) {
			return Promise.reject(rpcError(-32000, "Too many pending native RPC requests"));
		}
		const id = nextId++;
		return new Promise((resolve, reject) => {
			const entry = { resolve, reject, cleanup: [] };
			const timer = (ms, callback) => {
				const handle = setTimeout(callback, ms);
				entry.cleanup.push(() => clearTimeout(handle));
			};
			let cancelSent = false;
			const cancel = () => {
				if (cancelSent) return;
				cancelSent = true;
				send({ method: "$/cancelRequest", params: { id } });
			};
			pending.set(id, entry);
			const error = send({ id, method, params: params ?? {} });
			if (error) {
				settle(id, undefined, error);
				return;
			}
			if (!pending.has(id)) return;
			const defaultTimeout = options.timeout === undefined ? timeoutFor?.(method, params) : undefined;
			const timeout = options.timeout ?? defaultTimeout;
			if (timeout) timer(timeout, () => {
				settle(id, undefined, rpcError(-32603, `${method} timed out after ${timeout} ms`));
				if (defaultTimeout) cancel();
			});
			const signal = options.signal;
			if (signal) {
				const onAbort = () => {
					if (!pending.has(id)) return;
					cancel();
					if (pending.has(id) && options.abortTimeout !== undefined) {
						timer(options.abortTimeout, () => settle(id, undefined, rpcError(CANCELLED, options.abortMessage ?? `${method} cancelled`)));
					}
				};
				if (signal.aborted) queueMicrotask(onAbort);
				else {
					signal.addEventListener("abort", onAbort, { once: true });
					entry.cleanup.push(() => signal.removeEventListener("abort", onAbort));
				}
			}
		});
	};

	const serve = async ({ id, method, params }, bytes) => {
		if (method === "$/cancelRequest") {
			incoming.get(params?.id)?.abort();
			return;
		}
		if (id !== undefined && incoming.has(id)) {
			respond({ id: null, error: { code: -32600, message: "Duplicate native RPC request ID" } });
			return;
		}
		if (!Object.hasOwn(handlers, method)) {
			if (id !== undefined) respond({ id, error: { code: -32601, message: `Unknown method ${method}` } });
			return;
		}
		const active = id === undefined ? notifications : incoming;
		if (active.size >= IN_FLIGHT_LIMIT || incomingBytes + bytes > INCOMING_BYTES) {
			if (id !== undefined) respond({ id, error: { code: -32000, message: "Too many in-flight native RPC messages" } });
			else if (!notificationOverflow) {
				notificationOverflow = true;
				log("Too many in-flight native RPC messages; dropping notifications");
			}
			return;
		}
		const controller = new AbortController();
		incomingBytes += bytes;
		if (id === undefined) {
			notificationOverflow = false;
			notifications.add(controller);
		} else {
			incoming.set(id, controller);
		}
		try {
			const args = params ?? {};
			authorize?.(method, args);
			const handler = handlers[method];
			const reply = handler(args, controller.signal);
			const result = typeof reply?.then === "function" ? await reply : reply;
			if (id !== undefined) respond({ id, result: result === undefined ? null : result });
		} catch (error) {
			const code = error?.rpcCode ?? -32603;
			if (id !== undefined) respond({ id, error: { code, message: messageOf(error), data: error?.rpcData } });
			else if (!closed) log(`${method} failed: ${messageOf(error)}`);
		} finally {
			incomingBytes -= bytes;
			if (id === undefined) notifications.delete(controller);
			else incoming.delete(id);
		}
	};

	const receive = (line, bytes = Buffer.byteLength(line)) => {
		if (closed || !line.trim()) return;
		let message;
		try {
			message = JSON.parse(line);
		} catch {
			log(`invalid JSON on stdout: ${line.slice(0, 200)}`);
			return;
		}
		if (typeof message?.method === "string") {
			void serve(message, bytes);
			return;
		}
		const error = message?.error ? rpcError(message.error.code, message.error.message, message.error.data) : undefined;
		settle(message?.id, message?.result, error);
	};

	const close = (error) => {
		if (closed) return;
		closed = error;
		for (const id of [...pending.keys()]) settle(id, undefined, error);
		for (const controller of incoming.values()) controller.abort();
		for (const controller of notifications) controller.abort();
		incoming.clear();
		notifications.clear();
	};

	return {
		request,
		notify(method, params) {
			const error = send({ method, params: params ?? {} });
			if (error && !closed) log(`${method} failed: ${messageOf(error)}`);
		},
		receive,
		close,
		get closed() {
			return closed;
		},
	};
}
