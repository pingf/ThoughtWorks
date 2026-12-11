import type { ReturnValidationResult, SwarmMember, SwarmPost } from "@/bindings";

/** Structured post kind parsed by `ide-agent` from a post's leading tag. */
export type SwarmPostKind = "done" | "blocked" | "report" | "error" | "silent" | "stall";

const SYSTEM_AUTHORS = new Set(["thoughtworks", "openidea"]);

/** Recognizes system-authored swarm posts (`thoughtworks` and legacy `openidea`). */
export function isSystemAuthor(author: string): boolean {
  return SYSTEM_AUTHORS.has(author.toLowerCase());
}

const KNOWN_POST_KINDS = new Set<string>(["done", "blocked", "report", "error", "silent", "stall"]);

/** Structured `kind` from the backend when present, falling back to leading tag parsing for older posts. */
export function postKindOf(post: SwarmPost): SwarmPostKind | null {
  const structured = (post as SwarmPost & { kind?: SwarmPostKind | null }).kind;
  if (structured && KNOWN_POST_KINDS.has(structured)) return structured;
  const head = post.text.trimStart().slice(0, 200);
  const match = /^(?:@[\w.-]+\s+)*\[(done|blocked|report|error|silent|stall)\]/i.exec(head);
  if (match) return match[1]!.toLowerCase() as SwarmPostKind;
  return null;
}

/** Structured return-contract validation attached to a post, if any. */
export function postValidationOf(post: SwarmPost): ReturnValidationResult | null {
  return (post as SwarmPost & { validation?: ReturnValidationResult | null }).validation ?? null;
}

/** Whether a post starts with a `[warning]` tag (e.g. non-strict contract warning). */
export function isWarningPost(post: SwarmPost): boolean {
  const head = post.text.trimStart().slice(0, 200);
  return /^(?:@[\w.-]+\s+)*\[warning\]/i.test(head);
}

/** The persisted roster keeps the brief's sequence. Departures are recorded as system posts. */
export function departures(posts: readonly SwarmPost[]) {
  const removed = new Map<string, number>();
  for (const post of posts) {
    if (!isSystemAuthor(post.author)) continue;
    const match = /^([\w.-]+) was removed from the swarm(?: with its helpers ([\w., -]+))?\.$/.exec(post.text);
    if (!match) continue;
    removed.set(match[1]!, post.seq);
    for (const helper of match[2]?.split(", ") ?? []) removed.set(helper, post.seq);
  }
  return removed;
}

export function isPostRecipient(
  mention: string,
  member: SwarmMember,
  seq: number,
  removed: ReadonlyMap<string, number>,
) {
  if (mention === member.name) return true;
  const joined = member.briefSeq ?? 0;
  const left = removed.get(member.name);
  if (seq < joined || (left != null && left >= joined && seq > left)) return false;
  if (member.removed && left == null) return false;
  return mention === "all" || member.name.replace(/-\d+$/, "") === mention;
}

export function filterPosts(posts: readonly SwarmPost[], query: string, from: string, to?: SwarmMember) {
  const needle = query.trim().toLowerCase();
  if (!needle && !from && !to) return posts;
  const removed = to ? departures(posts) : new Map<string, number>();
  return posts.filter(
    (p) =>
      (!from || p.author === from) &&
      (!to || (p.mentions ?? []).some((m) => isPostRecipient(m, to, p.seq, removed))) &&
      (!needle || [p.text, p.author, ...(p.mentions ?? []), `#${p.seq}`].some((s) => s.toLowerCase().includes(needle))),
  );
}

/** Count each post once per directed pair, even when it names someone both directly and through a group. */
export function mentionGraph(
  members: readonly SwarmMember[],
  posts: readonly SwarmPost[],
  count: number,
  expandAll: boolean,
) {
  const edges = new Map<string, { from: string; to: string; count: number }>();
  const active = new Set<string>();
  const history = posts.slice(0, count);
  const removed = departures(posts);
  let lastRecipients: string[] = [];
  for (const post of history) {
    if (isSystemAuthor(post.author)) continue;
    active.add(post.author);
    const recipients = new Set<string>();
    for (const mention of post.mentions ?? []) {
      if (mention === "all" && !expandAll) {
        recipients.add("@all");
        continue;
      }
      for (const member of members) {
        if (isPostRecipient(mention, member, post.seq, removed)) recipients.add(member.name);
      }
    }
    recipients.delete(post.author);
    if (post === history[history.length - 1]) lastRecipients = [...recipients];
    for (const to of recipients) {
      active.add(to);
      const key = post.author + ":" + to;
      const edge = edges.get(key);
      if (edge) edge.count++;
      else edges.set(key, { from: post.author, to, count: 1 });
    }
  }
  return { edges: [...edges.values()], active, lastRecipients };
}
