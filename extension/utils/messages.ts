/**
 * When a sent tab is closed: never; once the server has its page (it kept the browser's copy, or
 * had the page archived already); or once the page is archived, its note written.
 */
export type CloseWhen = 'never' | 'kept' | 'archived';
export const CLOSE_WHEN: readonly CloseWhen[] = ['never', 'kept', 'archived'];

/** The popup asks the background to send these tabs. */
export interface SendTabs {
  type: 'tabkeeper:send';
  tabIds: number[];
  /** Summaries only: the pages' tags come later, from `tabkeeper revise-tags`. */
  tagsLater: boolean;
  /** When the sent tabs close. */
  close: CloseWhen;
}

/** The background's answer: whether it started. */
export interface SendStarted {
  started: boolean;
  reason?: string;
}

/** The popup asks the background to reopen the tabs it closed since the last send. */
export interface ReopenTabs {
  type: 'tabkeeper:reopen';
}

export function isSendTabs(message: unknown): message is SendTabs {
  if (typeof message !== 'object' || message === null) return false;
  const m = message as Partial<SendTabs>;
  return (
    m.type === 'tabkeeper:send' &&
    Array.isArray(m.tabIds) &&
    m.tabIds.every((id) => Number.isInteger(id)) &&
    typeof m.tagsLater === 'boolean' &&
    CLOSE_WHEN.includes(m.close as CloseWhen)
  );
}

export function isReopenTabs(message: unknown): message is ReopenTabs {
  return typeof message === 'object' && message !== null && (message as Partial<ReopenTabs>).type === 'tabkeeper:reopen';
}
