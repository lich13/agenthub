// AgentHub status extension for Pi. AgentHub installs, upgrades, and removes
// this file; edit it only if AgentHub should stop managing it.
//
// While a session is open it keeps `<status dir>/<pid>.json` current: the
// session this Pi process holds, whether a run is going, how the last run
// settled, which dialog waits for the user, and whether it wakes AgentHub.
// AgentHub only reads it. When a run settles or a dialog opens it wakes the
// AgentHub monitor with the session id, so the monitor reads that session.
// Every write is synchronous, so writes never interleave, and every handler
// swallows its own errors so that status reporting cannot disturb Pi.
import { spawn } from "node:child_process";
import { randomUUID } from "node:crypto";
import * as fs from "node:fs";
import * as path from "node:path";

const STATUS_DIR: string = __AGENTHUB_STATUS_DIR__;
// Command that wakes this host's AgentHub monitor, or null without one; the
// session id is appended as its last argument.
const WAKE: string[] | null = __AGENTHUB_WAKE__;

type Settled = { atMs: number; leafId: string | null; aborted: boolean };
type Prompt = {
	id: string;
	kind: string;
	title: string | null;
	startedAtMs: number;
	leafId: string | null;
};
type Registration = {
	v: 1;
	pid: number;
	startedAtMs: number;
	sessionId: string;
	sessionFile: string;
	cwd: string;
	state: "running" | "idle";
	settled: Settled | null;
	prompt: Prompt | null;
	wake: boolean;
	updatedAtMs: number;
};

const pid = process.pid;
const startedAtMs = Math.round(Date.now() - process.uptime() * 1000);
const statusFile = path.join(STATUS_DIR, `${pid}.json`);

function quietly(action: () => void): void {
	try {
		action();
	} catch {
		// Status reporting is best effort.
	}
}

function alive(other: number): boolean {
	try {
		process.kill(other, 0);
		return true;
	} catch (error) {
		return (error as { code?: string } | null)?.code === "EPERM";
	}
}

// Removes registrations and temporary files of processes that are gone.
function sweep(): void {
	for (const name of fs.readdirSync(STATUS_DIR)) {
		const match = /^(\d+)\.json$/.exec(name) ?? /^\.(\d+)-[0-9a-f-]+\.tmp$/.exec(name);
		const owner = match ? Number(match[1]) : 0;
		if (owner > 1 && owner !== pid && !alive(owner)) {
			quietly(() => fs.rmSync(path.join(STATUS_DIR, name), { force: true }));
		}
	}
}

function write(record: Registration): void {
	record.updatedAtMs = Date.now();
	fs.mkdirSync(STATUS_DIR, { recursive: true, mode: 0o700 });
	const temporary = path.join(STATUS_DIR, `.${pid}-${randomUUID()}.tmp`);
	try {
		fs.writeFileSync(temporary, JSON.stringify(record), { mode: 0o600, flag: "wx" });
		fs.renameSync(temporary, statusFile);
	} catch (error) {
		quietly(() => fs.rmSync(temporary, { force: true }));
		throw error;
	}
}

function forget(): void {
	fs.rmSync(statusFile, { force: true });
}

function wake(sessionId: string): void {
	if (!WAKE) return;
	const args = sessionId ? [...WAKE.slice(1), sessionId] : WAKE.slice(1);
	const child = spawn(WAKE[0], args, { detached: true, stdio: "ignore" });
	child.on("error", () => {});
	child.unref();
}

function leafId(ctx: any): string | null {
	const id = ctx?.sessionManager?.getLeafId?.();
	return typeof id === "string" ? id : null;
}

export default function agenthubStatus(pi: any): void {
	let record: Registration | null = null;
	let swept = false;

	function update(change: (record: Registration) => void): boolean {
		if (!record) return false;
		const current = record;
		quietly(() => {
			change(current);
			write(current);
		});
		return true;
	}

	pi.on("session_start", (_event: any, ctx: any) => {
		quietly(() => {
			const manager = ctx.sessionManager;
			const sessionFile = manager.getSessionFile();
			// Sessions kept only in memory (`--no-session`) have no file to report.
			if (typeof sessionFile !== "string" || sessionFile === "") {
				record = null;
				forget();
				return;
			}
			record = {
				v: 1,
				pid,
				startedAtMs,
				sessionId: String(manager.getSessionId() ?? ""),
				sessionFile: path.resolve(sessionFile),
				cwd: String(ctx.cwd ?? manager.getCwd() ?? ""),
				state: ctx.isIdle?.() === false ? "running" : "idle",
				settled: null,
				prompt: null,
				wake: WAKE !== null,
				updatedAtMs: 0,
			};
			write(record);
			if (!swept) {
				swept = true;
				sweep();
			}
		});
	});

	pi.on("agent_start", () => {
		update((current) => {
			current.state = "running";
			current.settled = null;
		});
	});

	pi.on("agent_settled", (event: any, ctx: any) => {
		const reported = update((current) => {
			current.state = "idle";
			current.settled = { atMs: Date.now(), leafId: leafId(ctx), aborted: event?.aborted === true };
		});
		if (reported) quietly(() => wake(record?.sessionId ?? ""));
	});

	// Pi coalesces nested dialogs into one span; each span gets its own id.
	pi.on("ui_prompt_start", (event: any, ctx: any) => {
		const reported = update((current) => {
			current.prompt = {
				id: randomUUID(),
				kind: typeof event?.kind === "string" ? event.kind : "",
				title: typeof event?.title === "string" ? event.title : null,
				startedAtMs: Date.now(),
				leafId: leafId(ctx),
			};
		});
		if (reported) quietly(() => wake(record?.sessionId ?? ""));
	});

	pi.on("ui_prompt_end", () => {
		update((current) => {
			current.prompt = null;
		});
	});

	pi.on("session_shutdown", () => {
		record = null;
		quietly(forget);
	});
}
