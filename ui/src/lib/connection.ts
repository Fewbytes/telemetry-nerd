import type { Presence, Thread } from "./api";

export type DaemonState = "connecting" | "connected" | "reconnecting";
export type Tone = "ok" | "warn" | "off" | "error" | "neutral";
export type MessageStatus = "queued" | "delivered" | "answered";

export interface Pill {
  label: string;
  tone: Tone;
  detail: string;
}

/** What the header pill shows for the daemon socket state and the latest presence frame. */
function withSessions(detail: string, presence: Presence): string {
  const live = (presence.sessions ?? []).filter((s) => s.status === "live");
  if (live.length === 0) return detail;
  const list = live.map((s) => `${s.consumer} (${s.mode ?? "?"})`).join(", ");
  return `${detail}\nConnected sessions: ${list}`;
}

/** Who the viewed workspace's messages go to: the running sessions bound to it (`bound`: a
 * session that ended is not waited on), else the first session to read them. */
function withBound(detail: string, presence: Presence): string {
  if (!presence.workspace_id) return detail;
  const bound = presence.bound ?? [];
  const to = bound.length > 0
    ? `Messages here go to ${bound.length === 1 ? "the session" : "each session"} bound to this workspace: ${bound.join(", ")}`
    : "No running session is bound to this workspace: its messages go to the first session that reads them.";
  return `${detail}\n${to}`;
}

/** The session part of a per-session consumer id (claude-a1b2 → a1b2); plain ids pass through. */
function shortSession(consumer: string): string {
  return consumer.includes("-") ? consumer.slice(consumer.indexOf("-") + 1) : consumer;
}

/**
 * Effective presence status (783): per-session bridges register as claude-<sid>, so the
 * UI consumer's own frame can be offline while sessions are live — derive from the
 * session list when it is present, falling back to the frame for legacy daemons.
 */
function effectiveStatus(presence: Presence): Presence["status"] {
  const sessions = presence.sessions ?? [];
  if (sessions.length === 0) return presence.status;
  if (sessions.some((s) => s.status === "live")) return "live";
  return "terminal";
}

function sessionLabel(presence: Presence): string | null {
  const live = (presence.sessions ?? []).filter((s) => s.status === "live");
  if (live.length === 0) return null;
  if (live.length === 1) return `Claude live · ${shortSession(live[0].consumer)}`;
  return `${live.length} Claude sessions live`;
}

export function pill(daemon: DaemonState, presence: Presence | null): Pill {
  const p = pillOf(daemon, presence);
  return presence === null || daemon === "reconnecting" ? p : { ...p, detail: withBound(p.detail, presence) };
}

function pillOf(daemon: DaemonState, presence: Presence | null): Pill {
  if (daemon === "reconnecting") {
    return {
      label: "Daemon unreachable", tone: "error",
      detail: "Lost the connection to the Telemetry Nerd daemon; reconnecting…",
    };
  }
  if (presence === null) {
    return { label: "Connecting…", tone: "neutral", detail: "Waiting for the daemon." };
  }
  switch (effectiveStatus(presence)) {
    case "live":
      return {
        label: sessionLabel(presence) ?? "Claude live", tone: "ok",
        detail: withSessions("Questions reach Claude as soon as you send them.", presence),
      };
    case "terminal":
      return {
        label: "Claude connected", tone: "ok",
        detail: withSessions(
          "Claude sees UI questions when you next send a message in its terminal.",
          presence,
        ),
      };
    case "offline":
      return {
        label: "Claude offline", tone: "off",
        detail: withSessions(
          "No Claude session is connected. Questions are kept and delivered when one starts.",
          presence,
        ),
      };
  }
}

/** Delivery state of a user's message: null for Claude's messages or before presence is known. */
export function messageStatus(
  thread: Thread, index: number, presence: Presence | null,
): MessageStatus | null {
  const m = thread.messages[index];
  if (m.author !== "user") return null;
  if (thread.messages.slice(index + 1).some((r) => r.author === "claude")) return "answered";
  if (presence === null || m.seq === null) return null;
  // delivered once one session has it (several may be bound: one that never reads does not
  // hold it back); queued until then, waiting for a running session (one that ended is no
  // recipient: what was for it goes to the next session that reads)
  const missed = presence.undelivered ?? [];
  return m.seq <= presence.delivered_up_to && !missed.includes(m.seq) ? "delivered" : "queued";
}

/** Composer placeholder suffix telling the user where a message will go. */
export function composeHint(presence: Presence | null): string {
  switch (presence?.status) {
    case "terminal":
      return " — Claude sees it on your next terminal message";
    case "offline":
      return " — Claude offline, delivered when it connects";
    default:
      return "";
  }
}
