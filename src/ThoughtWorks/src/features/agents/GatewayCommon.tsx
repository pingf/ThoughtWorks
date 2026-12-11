import { useState, type ReactNode } from "react";
import { Badge, Button, Dialog } from "dishui/host";
import { formatMessage, useTx } from "@/platform/i18n";
import { gatewayError, isGatewayConflict, type ReloadGateway } from "./gateway";
import { useGatewayOperation } from "./gatewayState";
import styles from "./Gateway.module.css";

export function GatewayEnabled({ enabled }: { enabled: boolean }) {
  return <Badge tone={enabled ? "success" : undefined}>{enabled ? "Enabled" : "Disabled"}</Badge>;
}

export function GatewayLoading({ label }: { label: string }) {
  return (
    <div className={styles.loading} role="status" aria-label={label}>
      <span>{label}</span>
      <div className={styles.skeleton} aria-hidden />
      <div className={styles.skeleton} aria-hidden />
      <div className={styles.skeleton} aria-hidden />
    </div>
  );
}

export function GatewayError({
  error,
  label,
  retry,
  pending = false,
}: {
  error: unknown;
  label: string;
  retry?: () => void;
  pending?: boolean;
}) {
  if (error == null) return null;
  return (
    <div className={styles.error} role="alert">
      <span>
        {label}: {gatewayError(error)}
      </span>
      {retry && (
        <Button variant="secondary" size="small" disabled={pending} onClick={retry}>
          Retry
        </Button>
      )}
    </div>
  );
}

export function GatewaySaveError({
  error,
  reload,
  close,
}: {
  error: unknown;
  reload: ReloadGateway;
  close: () => void;
}) {
  const [confirmReload, setConfirmReload] = useState(false);
  const operation = useGatewayOperation();
  if (error == null) return null;
  if (!isGatewayConflict(error)) return <GatewayError error={error} label="Could not save. Your edits are kept" />;
  return (
    <>
      <div className={styles.warning} role="alert">
        <strong>Configuration changed in another window.</strong>
        <span>Your edits are kept. Reload the latest configuration before editing again.</span>
        <Button variant="secondary" size="small" onClick={() => setConfirmReload(true)}>
          Reload latest…
        </Button>
      </div>
      {confirmReload && (
        <Dialog
          open
          title="Reload Model Gateway configuration"
          width={440}
          onClose={() => {
            if (!operation.pending) setConfirmReload(false);
          }}
          footer={
            <div className={styles.actions}>
              <Button
                variant="secondary"
                data-autofocus
                disabled={operation.pending}
                onClick={() => setConfirmReload(false)}
              >
                Keep editing
              </Button>
              <Button
                variant="primary"
                disabled={operation.pending}
                onClick={() =>
                  void operation.run(async () => {
                    await reload();
                    close();
                  })
                }
              >
                {operation.pending ? "Reloading…" : "Discard edits and reload"}
              </Button>
            </div>
          }
        >
          <div className={styles.form} aria-busy={operation.pending}>
            <p>Reloading replaces this unsaved edit with the latest saved configuration.</p>
            <GatewayError error={operation.error} label="Could not reload. Your edits are still kept" />
          </div>
        </Dialog>
      )}
    </>
  );
}

export function GatewayDeleteDialog({
  name,
  consequence,
  blocked,
  remove,
  reload,
  close,
}: {
  name: string;
  consequence: ReactNode;
  /** Why the object cannot be deleted now: shown instead of the consequence, with Delete disabled. */
  blocked?: string;
  remove: () => Promise<void>;
  reload: ReloadGateway;
  close: () => void;
}) {
  const tx = useTx();
  const operation = useGatewayOperation();
  return (
    <Dialog
      open
      title={formatMessage(tx("Delete {name}"), { name })}
      width={460}
      onClose={() => {
        if (!operation.pending) close();
      }}
      footer={
        <div className={styles.actions}>
          <Button variant="secondary" data-autofocus disabled={operation.pending} onClick={close}>
            Cancel
          </Button>
          <Button
            variant="destructive"
            disabled={!!blocked || operation.pending || isGatewayConflict(operation.error)}
            onClick={() =>
              void operation.run(async () => {
                await remove();
                close();
              })
            }
          >
            {operation.pending ? "Deleting…" : "Delete"}
          </Button>
        </div>
      }
    >
      <div className={styles.form} aria-busy={operation.pending}>
        {blocked ? (
          <p>
            <strong>{name}</strong> can’t be deleted yet. {blocked}
          </p>
        ) : (
          <p>
            Delete <strong>{name}</strong>? {consequence}
          </p>
        )}
        <GatewaySaveError error={operation.error} reload={reload} close={close} />
      </div>
    </Dialog>
  );
}
