// The board's API. Sound calls are under api/, TV calls under tv/api/ and each HDMI port's under
// tv/cecN/api/. Paths are relative: Home Assistant ingress adds a prefix.
// WEB_PASSWORD is asked once and kept in this browser only.

export const api = (() => {
  let onPassword = () => {};

  function token() {
    try {
      return localStorage.getItem("token") || "";
    } catch (e) {
      return "";
    }
  }

  function saveToken(value) {
    try {
      localStorage.setItem("token", value);
    } catch (e) {
      /* private mode: asked again next time */
    }
  }

  async function call(path, options = {}) {
    const bearer = token() ? { Authorization: "Bearer " + encodeURIComponent(token()) } : {};
    const r = await fetch(path, { ...options, headers: { "Content-Type": "application/json", "X-Web-UI": "1", ...bearer } });
    if (r.status === 401) {
      onPassword();
      throw new Error("password required");
    }
    const json = r.headers.get("content-type")?.includes("json") ? await r.json() : null;
    if (!r.ok) throw new Error(json?.error || r.statusText);
    return json;
  }

  return {
    saveToken,
    call,
    /** What to do when the board asks for the password. */
    whenPasswordNeeded: (f) => (onPassword = f),
    send: (path, body, method = "POST") => call(path, { method, body: body === undefined ? undefined : JSON.stringify(body) }),
    /** The event stream of a port. It cannot carry headers: the password goes in the address. */
    events: (path) => new EventSource(path + (token() ? "?token=" + encodeURIComponent(token()) : "")),
  };
})();
