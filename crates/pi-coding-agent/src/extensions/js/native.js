// Native extensions (docs/extensions/native-protocol.md): a child process speaks JSON-RPC on
// stdio, and this factory maps the protocol onto the `pi` API it receives.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { call } from "./bridge.js";
import { footerJson, hostMethods, needsCtx } from "./native_host.js";
import { autocompleteFactory, createRegistrar } from "./native_register.js";
import { CANCELLED, createPeer, readLines, rpcError, RPC_LINE_BYTES } from "./native_rpc.js";
import { createSurfaces } from "./native_ui.js";
import { NOTIFY_SOURCE } from "./ui.js";

export const PROTOCOL_VERSION = 1;
const INITIALIZE_MS = 10000;
const SHUTDOWN_MS = 2000;
const KILL_MS = 2000;
const CTX_WAIT_MS = 30000;
const POLL_MS = 250;
const STDERR_LINE_BYTES = 64 * 1024;
const STDIN_BACKLOG_BYTES = 2 * (RPC_LINE_BYTES + 1);
const STDIN_BACKLOG_MESSAGES = 256;
const MANAGED_TIMEOUTS = new Map([
	["tool.execute", 5 * 60 * 1000],
	["command.run", 5 * 60 * 1000],
	["command.complete", 5000],
	["autocomplete.suggest", 1500],
	["event", 30000],
	["shortcut.run", 30000],
	["virtualModel.route", 30000],
]);
const MANAGED_ENV = new Set([
	"PATH", "TMP", "TEMP", "TMPDIR", "LANG", "LANGUAGE", "LC_ALL", "LC_COLLATE", "LC_CTYPE", "LC_MESSAGES",
	"LC_MONETARY", "LC_NUMERIC", "LC_TIME", "PI_EXT_LOG",
]);
const WINDOWS_ENV = new Set(["SYSTEMROOT", "WINDIR"]);
const HOST_PERMISSIONS = new Map([
	["auth.getProviderAuth", "providerCredentials"],
	["exec", "subprocess"],
	["mcp.callTool", "mcp"],
	["event.context", "session"],
	["llm.complete", "network"],
]);
/** Optional protocol parts this host speaks, sent in `initialize` as `features`. */
const FEATURES = ["toolRenderers", "render.spinner", "render.refresh", "ui.getTheme", "theme_changed", "ui.working", "ui.chatStyle", "contextEntries", "toolResultExpander", "providerAuth", "contextEvents", "compactionInstructions"];
/** What `footer_changed` and `theme_changed` subscribers watch: the reader and the notification. */
const WATCHED = {
	footer: { read: () => footerJson(), notify: (value) => ["footer.changed", { footer: value }] },
	theme: { read: () => call("theme.current"), notify: (value) => ["theme.changed", { theme: value }] },
};

const safe = (read, fallback = null) => {
	try {
		return read() ?? fallback;
	} catch {
		return fallback;
	}
};

const safeText = (read) => JSON.stringify(safe(read));

const LOG_LEVEL = /^(error|warn|info|debug):\s*/;
const NOTIFY_TYPE = { error: "error", warn: "warning", info: "info", debug: "info" };

/** Whether pi draws the TUI now: stderr output would land in the editor box. */
const inTui = (state) => safe(() => state.ctx?.mode) === "tui" && safe(() => state.ctx.hasUI, false);

/** A stderr line of the child: a notification in the TUI (like upstream `ctx.ui.notify`), else stderr. */
function logLine(state, line) {
	const level = LOG_LEVEL.exec(line);
	const text = `[${state.path}] ${level ? line.slice(level[0].length) : line}`;
	if (inTui(state)) {
		const type = level ? NOTIFY_TYPE[level[1]] : "warning";
		if (safe(() => (state.ctx.ui.notify(text, type, { [NOTIFY_SOURCE]: state.path }), true), false)) return;
	}
	console.error(`[${state.path}] ${line}`);
}

/** The extension factory of one `pi.native` entry. */
export function nativeFactory(spec) {
	return (pi) => loadNative(pi, spec);
}

function managedAuthorization({ permissions, pluginId }) {
	if (permissions == null && pluginId == null) return undefined;
	const allowed = new Set(Array.isArray(permissions) ? permissions : []);
	const namespace = typeof pluginId === "string" && pluginId ? `pi-plugin-${pluginId}` : undefined;
	return (method, params) => {
		if (method === "pi.call") throw rpcError(-32003, "pi.call is unavailable to managed native plugins");
		let permission = HOST_PERMISSIONS.get(method);
		if (method.startsWith("session.") || method.startsWith("ctx.")) permission = "session";
		if (method.startsWith("settings.")) permission = "settings";
		if (permission && !allowed.has(permission)) throw rpcError(-32003, `${method} requires the ${permission} permission`);
		if (permission === "settings" && (!namespace || params.namespace !== namespace)) {
			throw rpcError(-32003, `${method} requires the plugin's own settings namespace`);
		}
	};
}

function childEnvironment(spec, managed) {
	if (!managed) return { ...process.env, ...(spec.env ?? {}) };
	const env = {};
	const windows = process.platform === "win32";
	for (const source of [process.env, spec.env ?? {}]) {
		for (const [key, value] of Object.entries(source)) {
			const name = windows ? key.toUpperCase() : key;
			if (MANAGED_ENV.has(name) || (windows && WINDOWS_ENV.has(name))) env[name] = value;
		}
	}
	return env;
}

function createState(pi, spec) {
	const state = {
		pi,
		spec,
		path: spec.extensionPath,
		ctx: undefined,
		commandCtx: undefined,
		loaded: false,
		dead: false,
		stopping: false,
		autocompleteInstalled: false,
		tools: new Set(),
		oauthProviders: new Set(),
		events: new Set(),
		// Boundary events whose `context` the extension reads; `null` until it says, then it gets
		// `context` for these only.
		contextEvents: null,
		// Boundary events the child handles now, by `eventId`, for `event.context`.
		boundaryEvents: new Map(),
		nextEventId: 1,
		flags: [],
		triggers: [],
		updates: new Map(),
		subscriptions: new Map(),
		log: (line) => logLine(state, line),
		currentCtx() {
			const ctx = state.commandCtx ?? state.ctx;
			if (!ctx) throw rpcError(-32002, "No event has reached this extension yet");
			return ctx;
		},
		capture(ctx) {
			if (!ctx || state.dead) return;
			state.ctx = ctx;
			for (const finish of state.ctxWaiters) finish();
			state.installAutocomplete();
			state.startPoll();
		},
		ctxWaiters: new Set(),
		/** Requests sent before the first event wait for its ctx. */
		whenCtx(signal) {
			return new Promise((resolve, reject) => {
				const finish = (error) => {
					clearTimeout(timer);
					signal.removeEventListener("abort", abort);
					state.ctxWaiters.delete(finish);
					if (error) reject(error);
					else resolve();
				};
				const abort = () => finish(rpcError(CANCELLED, "Context request cancelled"));
				const timer = setTimeout(() => finish(rpcError(-32002, "No event has reached this extension yet")), CTX_WAIT_MS);
				timer.unref?.();
				state.ctxWaiters.add(finish);
				signal.addEventListener("abort", abort, { once: true });
			});
		},
		/** The last JSON text of each watched kind (`footer`, `theme`); undefined until the first check. */
		watched: new Map(),
		pollTimer: undefined,
		watch(kind) {
			if (!state.watched.has(kind)) state.watched.set(kind, state.pollTimer ? safeText(WATCHED[kind].read) : undefined);
			state.startPoll();
		},
		/** `footer.changed` and `theme.changed` for their subscribers: one check per POLL_MS in `tui` mode. */
		startPoll() {
			const idle = state.watched.size === 0 || state.pollTimer || state.dead || state.stopping;
			if (idle || safe(() => state.ctx?.mode) !== "tui") return;
			for (const [kind, last] of state.watched) if (last === undefined) state.watched.set(kind, safeText(WATCHED[kind].read));
			state.pollTimer = setInterval(() => {
				for (const [kind, last] of state.watched) {
					const value = safe(WATCHED[kind].read);
					const text = JSON.stringify(value);
					if (text === last || value === null) continue;
					state.watched.set(kind, text);
					state.peer.notify(...WATCHED[kind].notify(value));
				}
			}, POLL_MS);
			state.pollTimer.unref?.();
		},
		stopPoll() {
			clearInterval(state.pollTimer);
			state.pollTimer = undefined;
		},
		installAutocomplete() {
			if (state.autocompleteInstalled || state.triggers.length === 0 || !safe(() => state.ctx?.hasUI, false)) return;
			state.autocompleteInstalled = true;
			state.ctx.ui.addAutocompleteProvider(autocompleteFactory(state));
		},
	};
	return state;
}

function initializeParams(state) {
	const info = safe(() => call("config.info"), {});
	return {
		protocolVersion: PROTOCOL_VERSION,
		piVersion: info.version ?? null,
		cwd: process.cwd(),
		agentDir: info.agentDir ?? null,
		extensionPath: state.path,
		platform: process.platform,
		mode: info.loadMode?.mode ?? safe(() => call("ctx.mode", 0)),
		hasUI: info.loadMode?.hasUI ?? safe(() => call("ctx.hasUI", 0), false),
		flags: {},
		features: FEATURES,
	};
}

function finishChild(state, error) {
	if (state.dead) return;
	state.dead = true;
	state.stopPoll();
	clearTimeout(state.killTimer);
	for (const finish of state.ctxWaiters) finish(error);
	state.peer.close(error);
	state.boundaryEvents.clear();
	state.updates.clear();
	state.surfaces.closeAll();
	for (const unsubscribe of state.subscriptions.values()) safe(unsubscribe);
	state.subscriptions.clear();
	if (state.stopping || !state.loaded) return;
	if (!inTui(state)) state.log(error.message);
	safe(() => state.ctx?.ui.notify(error.message, "error"));
	safe(() => state.spec.forgetTools?.([...state.tools]));
}

function terminateChild(state, error) {
	try {
		finishChild(state, error);
	} finally {
		safe(() => state.child.kill("SIGKILL"));
		state.child.stdin?.destroy();
		state.child.stdout?.destroy();
		state.child.stderr?.destroy();
	}
}

async function stop(state) {
	if (state.dead || state.stopping) return;
	state.stopping = true;
	state.stopPoll();
	await state.peer.request("shutdown", {}, { timeout: SHUTDOWN_MS }).catch(() => undefined);
	if (state.dead) return;
	state.peer.notify("exit");
	if (state.dead) return;
	state.child.stdin?.end();
	state.killTimer = setTimeout(() => {
		terminateChild(state, new Error(`Native extension ${state.path} did not exit after shutdown`));
	}, KILL_MS);
	state.killTimer.unref?.();
}

async function loadNative(pi, spec) {
	const state = createState(pi, spec);
	const authorize = managedAuthorization(spec);
	state.surfaces = createSurfaces(state);
	const registrar = createRegistrar(state);
	const contextual = Object.entries({ ...hostMethods(state), ...state.surfaces.methods }).map(([method, handler]) => [
		method,
		(params, signal) => {
			if (needsCtx(method, params) && !state.ctx && !state.commandCtx) {
				return state.whenCtx(signal).then(() => {
					if (signal.aborted) throw rpcError(CANCELLED, "Context request cancelled");
					return handler(params, signal);
				});
			}
			return handler(params, signal);
		},
	]);
	const handlers = { ...Object.fromEntries(contextual), ...registrar.methods };
	const child = spawn(spec.command, spec.args ?? [], {
		env: childEnvironment(spec, Boolean(authorize)),
		stdio: ["pipe", "pipe", "pipe"],
	});
	state.child = child;
	const fail = (error) => terminateChild(state, error);
	let writesPending = 0;
	state.peer = createPeer({
		write(text, bytes) {
			if (!child.stdin || child.stdin.destroyed || child.stdin.writableEnded) throw new Error("Native RPC stdin is closed");
			if (writesPending >= STDIN_BACKLOG_MESSAGES || child.stdin.writableLength + bytes > STDIN_BACKLOG_BYTES) {
				throw new Error("Native RPC stdin backlog limit exceeded");
			}
			writesPending++;
			child.stdin.write(text, () => { writesPending--; });
		},
		handlers,
		log: state.log,
		authorize,
		timeoutFor: authorize ? (method, params) => (
			method === "event" && params?.name === "session_shutdown" ? SHUTDOWN_MS : MANAGED_TIMEOUTS.get(method)
		) : undefined,
		onTransportFailure: fail,
	});
	child.on("error", (error) => {
		const action = state.loaded ? `Native extension ${state.path}` : `Failed to start native extension ${spec.command}`;
		fail(new Error(`${action}: ${error.message}`));
	});
	child.on("exit", (code, signal) => {
		const reason = signal ? `signal ${signal}` : `code ${code}`;
		finishChild(state, new Error(`Native extension ${state.path} exited with ${reason}`));
	});
	child.stdin?.on("error", (error) => fail(new Error(`Native RPC stdin: ${error.message}`)));
	child.stdout?.on("error", (error) => fail(new Error(`Native RPC stdout: ${error.message}`)));
	child.stderr?.on("error", (error) => state.log(`stderr: ${error.message}`));
	if (child.stdout) readLines(child.stdout, state.peer.receive, {
		maxBytes: RPC_LINE_BYTES,
		onOverflow() {
			fail(new Error(`Native RPC stdout line exceeds ${RPC_LINE_BYTES} bytes`));
			return false;
		},
	});
	if (child.stderr) readLines(child.stderr, state.log, {
		maxBytes: STDERR_LINE_BYTES,
		onOverflow: () => state.log(`stderr line exceeds ${STDERR_LINE_BYTES} bytes`),
	});

	try {
		await once(child, "spawn");
		const init = await state.peer.request("initialize", initializeParams(state), { timeout: INITIALIZE_MS });
		if (init?.protocolVersion !== PROTOCOL_VERSION) {
			throw new Error(`native extension speaks protocol ${init?.protocolVersion}; pi speaks 1..${PROTOCOL_VERSION}`);
		}
		registrar.apply(init);
		pi.on("session_start", (event, ctx) => {
			state.capture(ctx);
			return state.events.has("session_start") ? registrar.forward("session_start", event, ctx) : undefined;
		});
		pi.on("session_shutdown", async (event, ctx) => {
			let result;
			try {
				if (state.events.has("session_shutdown")) result = await registrar.forward("session_shutdown", event, ctx);
			} finally {
				await stop(state);
			}
			return result;
		});
		state.peer.notify("initialized");
		if (state.peer.closed) throw state.peer.closed;
		state.loaded = true;
	} catch (error) {
		const reason = state.peer.closed ?? error;
		fail(reason);
		throw reason;
	}
}

