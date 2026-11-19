/* KrewOS cosmos: motion and live patches over server-rendered facts.
 *
 * The page is complete without this script. Everything here either animates what the server
 * rendered, patches the DOM from server events or `/ui/*` HTML, or previews the user's own
 * unsaved input. Modules are concatenated in file order into one scope (see shell_progressive.rs).
 */
(function () {
  "use strict";

  const cosmosRoot = () => document.querySelector("[data-cosmos]");
