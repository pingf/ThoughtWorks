import { useMemo } from "react";
import { BacklinksPanel, type Backlink } from "dishui/graph";
import type { WikiConnection, WikiConnections } from "@/bindings";
import { tx } from "@/platform/i18n";

function links(section: string, values: WikiConnection[]): Backlink[] {
  return values.map((link, index) => ({ ...link, id: `${section}:${link.pageId}:${link.line}:${index}` }));
}

export function KnowledgeConnections({ connections, loading, stale, error, onRetry, onOpen }: {
  connections: WikiConnections | null;
  loading: boolean;
  stale: boolean;
  error: string | null;
  onRetry: () => void;
  onOpen: (id: string, anchor?: string) => void;
}) {
  const items = useMemo(() => ({
    backlinks: links("backlinks", connections?.backlinks ?? []),
    outgoing: links("outgoing", connections?.outgoing ?? []),
    mentions: links("mentions", connections?.mentions ?? []),
  }), [connections]);
  return <BacklinksPanel {...items} translate={tx} loading={loading} stale={stale}
    error={error ?? undefined} onRetry={onRetry}
    onOpen={(link) => onOpen(link.pageId, link.id.startsWith("outgoing:") ? link.anchor : undefined)} />;
}
