/** The popup asks the background to send these tabs. */
export interface SendTabs {
  type: 'tabkeeper:send';
  tabIds: number[];
  /** Summaries only: the pages' tags come later, from `tabkeeper revise-tags`. */
  tagsLater: boolean;
}

/** The background's answer: whether it started. */
export interface SendStarted {
  started: boolean;
  reason?: string;
}

export function isSendTabs(message: unknown): message is SendTabs {
  if (typeof message !== 'object' || message === null) return false;
  const m = message as Partial<SendTabs>;
  return (
    m.type === 'tabkeeper:send' &&
    Array.isArray(m.tabIds) &&
    m.tabIds.every((id) => Number.isInteger(id)) &&
    typeof m.tagsLater === 'boolean'
  );
}
