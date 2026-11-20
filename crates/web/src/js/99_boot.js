
  /* ---- boot ---- */

  function boot() {
    // CSS reveals what only the script can do (e.g. reshaping an agent through the API).
    document.documentElement.setAttribute("data-scripted", "");
    wireWindowLifecycle();
    wireDialogBackdropGuard();
    const root = cosmosRoot();
    if (!root) {
      const userField = $(".login__field input[name=\"username\"]");
      const passField = $(".login__field input[name=\"password\"]");
      if (userField && passField) {
        const target = userField.value.trim() ? passField : userField;
        target.focus({ preventScroll: true });
      }
      wakeOrrery();
      followOrbit();
      return;
    }
    const view = root.getAttribute("data-view");
    if (view === "intimate" || view === "circle") pinStream();
    wireSigils();
    wireConstellation();
    wireComposerAttachments();
    wireLightbox();
    wireSouffle();
    wireGenesis();
    wireCircles();
    wireWorkspace();
    wireBrowser();
    wireRoutines();
    wireVault();
    wireTerminal();
    wirePermissions();
    wireDiff();
    connectEvents();
    if (view === "intimate" || view === "circle") focusComposerMessage();
  }

  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", boot);
  else boot();
})();
