
  /* ---- api: the only network caller; HTML is parsed only from /ui/* responses ---- */

  async function getHtml(path) {
    const response = await fetch(path, {
      headers: { Accept: "text/html" },
      credentials: "same-origin",
    });
    if (!response.ok) throw new Error(`GET ${path} answered ${response.status}`);
    const template = document.createElement("template");
    template.innerHTML = await response.text();
    return template.content;
  }

  async function sendJson(method, path, body) {
    try {
      const init = {
        method,
        headers: { Accept: "application/json" },
        credentials: "same-origin",
      };
      if (body !== undefined) {
        init.headers["Content-Type"] = "application/json";
        init.body = JSON.stringify(body);
      }
      const response = await fetch(path, init);
      let json = null;
      try {
        json = await response.json();
      } catch (_) {
        json = null;
      }
      return { ok: response.ok, status: response.status, json };
    } catch (_) {
      return { ok: false, status: 0, json: null };
    }
  }

  async function getJson(path) {
    return sendJson("GET", path);
  }

  async function postJson(path, body) {
    return sendJson("POST", path, body);
  }

  async function postAttachmentBytes(path, file, contentType) {
    try {
      const response = await fetch(path, {
        method: "POST",
        headers: {
          "Content-Type": contentType || "application/octet-stream",
          Accept: "application/json",
        },
        body: file,
        credentials: "same-origin",
      });
      let json = null;
      try {
        json = await response.json();
      } catch (_) {
        json = null;
      }
      return { ok: response.ok, status: response.status, json };
    } catch (_) {
      return { ok: false, status: 0, json: null };
    }
  }
