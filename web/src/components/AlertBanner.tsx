import type { DoneAlertDto } from "../types/generated";

interface Props {
  alerts: DoneAlertDto[];
  onAck: (id: number | null) => void;
}

export function AlertBanner({ alerts, onAck }: Props) {
  if (alerts.length === 0) {
    return null;
  }

  return (
    <section class="alert-stack" aria-live="polite" aria-label="Completed agents">
      <div class="alert-header">
        <span>Done ({alerts.length})</span>
        {alerts.length > 1 && (
          <button type="button" class="link-btn" onClick={() => onAck(null)}>
            Clear all
          </button>
        )}
      </div>
      {alerts.slice(0, 5).map((alert) => (
        <div key={alert.id} class="alert-card">
          <div>
            <div class="alert-title">
              {alert.agent} finished in {alert.project || "workspace"}
            </div>
            <div class="alert-meta">
              {alert.tab ? `${alert.tab} / ` : ""}
              {alert.pane} · {alert.status}
            </div>
          </div>
          <button
            type="button"
            class="icon-btn"
            onClick={() => onAck(alert.id)}
            aria-label={`Dismiss done alert for ${alert.pane}`}
          >
            Done
          </button>
        </div>
      ))}
    </section>
  );
}
