
  /* ---- lightbox: a user line's images, one at a time, in the server-rendered dialog ----
   *
   * Without script (or without `<dialog>`), each image link opens the file in a new tab; with
   * it, a plain click opens the modal on that image and steps through its line's siblings.
   */

  const lightboxState = { links: [], index: 0, opener: null };

  function lightboxDialog() {
    return $("[data-lightbox]");
  }

  function showLightboxImage(dialog, index) {
    const { links } = lightboxState;
    if (!links.length) return;
    lightboxState.index = (index + links.length) % links.length;
    const link = links[lightboxState.index];
    const image = $("[data-lightbox-image]", dialog);
    if (!image) return;
    image.setAttribute("src", link.getAttribute("href") || "");
    image.setAttribute("alt", $(".utterance__attachment-img", link)?.getAttribute("alt") || "");
  }

  function stepLightbox(delta) {
    const dialog = lightboxDialog();
    if (dialog && lightboxState.links.length > 1) {
      showLightboxImage(dialog, lightboxState.index + delta);
    }
  }

  function openLightbox(link) {
    const dialog = lightboxDialog();
    if (!dialog || typeof dialog.showModal !== "function") return false;
    const strip = link.closest(".utterance__attachments");
    lightboxState.links = strip ? $$(".utterance__attachment-link", strip) : [link];
    lightboxState.opener = link;
    const single = lightboxState.links.length < 2;
    for (const step of [$("[data-lightbox-prev]", dialog), $("[data-lightbox-next]", dialog)]) {
      if (!step) continue;
      if (single) step.setAttribute("hidden", "");
      else step.removeAttribute("hidden");
    }
    showLightboxImage(dialog, Math.max(0, lightboxState.links.indexOf(link)));
    if (!dialog.open) dialog.showModal();
    if (typeof syncOrbitPause === "function") syncOrbitPause();
    return true;
  }

  /** Delegated on the document: navigation re-renders the dialog with the rest of the cosmos. */
  function wireLightbox() {
    document.addEventListener("click", (event) => {
      const target = event.target;
      const dialog = lightboxDialog();
      if (dialog?.open && dialog.contains(target)) {
        const wasBackdrop =
          typeof isDialogBackdropClick === "function"
            ? isDialogBackdropClick(event, dialog)
            : target === dialog;
        if (wasBackdrop) dialog.close(); // the backdrop, outside the dialog's content
        else if (target.closest("[data-lightbox-close]")) dialog.close();
        else if (target.closest("[data-lightbox-prev]")) stepLightbox(-1);
        else if (target.closest("[data-lightbox-next]")) stepLightbox(1);
        return;
      }
      if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) {
        return;
      }
      const link = target?.closest?.(".utterance__attachment-link");
      if (link && openLightbox(link)) event.preventDefault();
    });
    document.addEventListener("keydown", (event) => {
      if (!lightboxDialog()?.open) return;
      if (event.key === "ArrowLeft" || event.key === "ArrowRight") {
        event.preventDefault();
        stepLightbox(event.key === "ArrowLeft" ? -1 : 1);
      }
    });
    // `close` does not bubble: listen while it travels down to the dialog.
    document.addEventListener(
      "close",
      (event) => {
        if (!event.target?.matches?.("[data-lightbox]")) return;
        if (typeof syncOrbitPause === "function") syncOrbitPause();
        if (typeof focusComposerMessage !== "function" || !focusComposerMessage()) {
          lightboxState.opener?.focus();
        }
        lightboxState.opener = null;
      },
      true,
    );
  }
