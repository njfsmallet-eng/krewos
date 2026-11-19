
  /* ---- composer souffle: send tickets and success-path notice clearing (contract-tested) ---- */

  let composerSendTicket = 0;

  /** Issue the next ticket when the draft has text or attachments; empty sends do not bump. */
  function composerIssueSendTicketForDraft(message, attachmentCount) {
    const trimmed = String(message ?? "").trim();
    const hasText = Boolean(trimmed) && trimmed !== "/";
    const hasAttachments = Number(attachmentCount) > 0;
    if (!hasText && !hasAttachments) return null;
    composerSendTicket += 1;
    return composerSendTicket;
  }

  /** Only the latest in-flight send may clear a refusal banner on HTTP success. */
  function composerShouldClearNoticeAfterSuccessfulSend(sendTicket) {
    return sendTicket === composerSendTicket;
  }

  function clearComposerNotice() {
    for (const notice of $$("[data-ui-notice]")) notice.remove();
  }
