// Dialogs: the modal frame, the Dialog class a dialog component extends, and opening one.
import { css, html, nothing } from "./lit.js";
import { Base, Live, define } from "./base.js";
import { LIMITS } from "./store.js";

// The page behind an open dialog stays where it is.
const lockScroll = (on) => (document.documentElement.style.overflow = on ? "hidden" : "");

/**
 * A modal dialog: a heading, the content, Cancel and OK. OK, or Enter in a text field, sends "ok":
 * its owner acts and calls close(). saving: locked until the work is done, Escape too. error: shown
 * above the buttons. "closed" when it closes either way.
 */
define("modal-dialog", class extends Base {
  static properties = { heading: {}, ok: {}, disabled: { type: Boolean }, saving: { type: Boolean }, error: {} };

  static css = css`
    dialog { width: min(420px, calc(100vw - 32px)); background: var(--card); color: var(--text); border: 1px solid var(--line); border-radius: 14px; padding: 20px; }
    dialog::backdrop { background: rgba(0,0,0,.45); }
    h2 { margin-bottom: 14px; }
    .body[inert] { opacity: .6; }
    .error { margin: 12px 0 0; color: var(--warn); }
    .actions { justify-content: flex-end; margin-top: 16px; }
  `;

  constructor() {
    super();
    this.ok = "OK";
  }

  render() {
    return html`
      <dialog aria-labelledby="t" @keydown=${this.enter} @cancel=${(e) => this.saving && e.preventDefault()} @close=${this.closed}>
        <h2 id="t">${this.heading}</h2>
        <div class="body" ?inert=${this.saving}><slot></slot></div>
        <p class="error" role="alert" ?hidden=${!this.error}>${this.error}</p>
        <div class="row actions">
          <button ?disabled=${this.saving} @click=${() => this.close()}>Cancel</button>
          <button class="primary" ?disabled=${this.disabled || this.saving} @click=${this.confirm}>${this.ok}</button>
        </div>
      </dialog>
    `;
  }

  disconnectedCallback() {
    super.disconnectedCallback();
    lockScroll(false);
  }

  get dialog() {
    return this.renderRoot.querySelector("dialog");
  }

  async show() {
    await this.updateComplete;
    this.dialog.showModal();
    lockScroll(true);
  }

  close() {
    this.dialog.close();
  }

  closed() {
    // A browser lets a page stop Escape only once in a row: open it again while it saves.
    if (this.saving && this.isConnected) return this.dialog.showModal();
    lockScroll(false);
    this.dispatchEvent(new Event("closed", { bubbles: true, composed: true }));
  }

  confirm() {
    if (!this.disabled && !this.saving) this.dispatchEvent(new Event("ok"));
  }

  enter(e) {
    if (e.key === "Enter" && e.composedPath()[0].matches?.("input[type=text], input[type=number]")) {
      e.preventDefault();
      this.confirm();
    }
  }
});

/**
 * A dialog component. openDialog() adds it and it shows itself. It gives its frame (heading, ok and
 * ready) and its body, and acts on OK in confirm(). submit(work) locks it while work runs: done, it
 * closes with result; failed, it stays open with the error.
 */
export class Dialog extends Live {
  static properties = { saving: { state: true }, error: { state: true } };

  render() {
    const { heading, ok = "OK", ready = true } = this.frame();
    return html`
      <modal-dialog heading=${heading} ok=${ok} ?disabled=${!ready} ?saving=${this.saving} error=${this.error || nothing} @ok=${this.confirm}>
        ${this.body()}
      </modal-dialog>
    `;
  }

  async firstUpdated() {
    await this.modal.show();
    this.opened();
  }

  get modal() {
    return this.renderRoot.querySelector("modal-dialog");
  }

  /** After it shows, for example to focus a field. */
  opened() {}

  async close(result = null) {
    this.result = result;
    // the frame learns that the work is over first
    await this.updateComplete;
    this.modal.close();
  }

  async submit(work, result = true) {
    if (this.saving) return;
    this.saving = true;
    this.error = "";
    try {
      await work();
      this.saving = false;
      await this.close(result);
    } catch (e) {
      this.saving = false;
      this.error = e.message;
    }
  }
}

// One dialog at a time: one asked for while another is open waits until that one closes.
let dialogs = Promise.resolve();

/** Opens a dialog component (its tag) with these properties. Resolves to its result: null when cancelled. */
export function openDialog(tag, properties = {}) {
  dialogs = dialogs.then(() => new Promise((resolve) => {
    const el = Object.assign(document.createElement(tag), properties);
    el.addEventListener("closed", () => {
      el.remove();
      resolve(el.result ?? null);
    }, { once: true });
    document.body.append(el);
  }));
  return dialogs;
}

/** A question, and a text field when it has a value. See ask(). */
define("ask-dialog", class extends Dialog {
  static properties = { heading: {}, text: {}, value: {}, ok: {}, max: { type: Number }, empty: { type: Boolean }, work: { attribute: false } };

  static css = css`
    input { width: 100%; }
  `;

  constructor() {
    super();
    Object.assign(this, { text: "", value: null, ok: "OK", max: LIMITS.name, empty: false, work: async () => {} });
  }

  frame() {
    return { heading: this.heading, ok: this.ok };
  }

  body() {
    return html`
      <p class="muted" ?hidden=${!this.text}>${this.text}</p>
      <input type="text" ?hidden=${this.value == null} .value=${this.value ?? ""} maxlength=${this.max} aria-label=${this.heading} autocomplete="off">
    `;
  }

  get input() {
    return this.value == null ? null : this.renderRoot.querySelector("input");
  }

  opened() {
    this.input?.focus();
    this.input?.select();
  }

  confirm() {
    const input = this.input, text = input?.value.trim();
    if (input && !text && !this.empty) return input.focus();
    const answer = input ? text : true;
    this.submit(() => this.work(answer), answer);
  }
});

/**
 * Asks in a dialog. With a value: a text field, and the answer is the text entered (empty only when
 * empty is set); else true. work(answer) runs before it closes; its error shows in the dialog. Null
 * when cancelled.
 */
export const ask = (question) => openDialog("ask-dialog", question);
