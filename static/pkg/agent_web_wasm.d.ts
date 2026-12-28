/* tslint:disable */
/* eslint-disable */
/**
 * The `ReadableStreamType` enum.
 *
 * *This API requires the following crate features to be activated: `ReadableStreamType`*
 */

export type ReadableStreamType = "bytes";

/**
 * A running agent.
 */
export class Agent {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    /**
     * The conversation as a JSON string (D-025): lossless `Vec<Message>`
     * serialization the JS layer persists per conversation and feeds
     * back via `load_history` when one is opened.
     */
    history(): string;
    /**
     * Replace the in-memory conversation with a persisted one (D-025:
     * opening a conversation). Refuses while a turn is running. The
     * history goes through oi-kit's `fix_conversation` first, so state
     * left by a crashed tab (dangling tool requests, empty messages)
     * is repaired before the model ever sees it.
     */
    loadHistory(json: string): void;
    /**
     * Answer a `confirm` event (D-010): allow or deny a tool call.
     */
    reply(id: string, allow: boolean): void;
    /**
     * Send a user message and run one turn. The returned promise resolves
     * when the turn ends (done, stopped, or rejected on error).
     */
    send(text: string): Promise<any>;
    /**
     * Run one command in the agent's shell (D-027): the interactive
     * terminal's entry point, and the same shell the `shell` tool drives.
     * The returned promise resolves with stdout, then stderr, then
     * `[exit N]` when non-zero — a promise because the shell is
     * event-loop driven (D-035): a command may wait on the user (the
     * `run_js` builtin's approval dialog) and must not block the thread.
     */
    shell(command: string): Promise<any>;
    /**
     * Cancel the running turn, if any.
     */
    stop(): void;
}

export class IntoUnderlyingByteSource {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    cancel(): void;
    pull(controller: ReadableByteStreamController): Promise<any>;
    start(controller: ReadableByteStreamController): void;
    readonly autoAllocateChunkSize: number;
    readonly type: ReadableStreamType;
}

export class IntoUnderlyingSink {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    abort(reason: any): Promise<any>;
    close(): Promise<any>;
    write(chunk: any): Promise<any>;
}

export class IntoUnderlyingSource {
    private constructor();
    free(): void;
    [Symbol.dispose](): void;
    cancel(): void;
    pull(controller: ReadableStreamDefaultController): Promise<any>;
}

/**
 * Route Rust panics to the browser console. The default
 * wasm32-unknown-unknown panic behaviour traps with no output, which
 * makes every panic look like "unreachable executed" in the JS layer.
 *
 * Installed via `#[wasm_bindgen(start)]` so it runs exactly once at
 * module instantiation — before any of our code, and never from inside
 * a function that could itself be running during a panic (calling
 * `set_hook` from a panicking thread panics with "cannot modify the
 * panic hook from a panicking thread", which once masked the real
 * message behind a second trap).
 */
export function install_panic_hook(): void;

/**
 * Start the agent runtime. Options (D-013):
 * - `onEvent` (required): `Function` called with one JSON string per event.
 * - `systemPrompt` (optional): replaces the default system prompt.
 * - `tools` (optional): D-015 tool definitions, as pure data.
 * - `config` (optional): opinionated bag (`model`, `baseUrl`, `apiKey`, ...).
 */
export function start(options: any): Agent;

export type InitInput = RequestInfo | URL | Response | BufferSource | WebAssembly.Module;

export interface InitOutput {
    readonly memory: WebAssembly.Memory;
    readonly __wbg_agent_free: (a: number, b: number) => void;
    readonly __wbg_intounderlyingbytesource_free: (a: number, b: number) => void;
    readonly __wbg_intounderlyingsink_free: (a: number, b: number) => void;
    readonly __wbg_intounderlyingsource_free: (a: number, b: number) => void;
    readonly agent_history: (a: number) => [number, number];
    readonly agent_loadHistory: (a: number, b: number, c: number) => [number, number];
    readonly agent_reply: (a: number, b: number, c: number, d: number) => void;
    readonly agent_send: (a: number, b: number, c: number) => any;
    readonly agent_shell: (a: number, b: number, c: number) => any;
    readonly rust_zstd_wasm_shim_calloc: (a: number, b: number) => number;
    readonly rust_zstd_wasm_shim_free: (a: number) => void;
    readonly rust_zstd_wasm_shim_malloc: (a: number) => number;
    readonly rust_zstd_wasm_shim_memcmp: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_memcpy: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_memmove: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_memset: (a: number, b: number, c: number) => number;
    readonly rust_zstd_wasm_shim_qsort: (a: number, b: number, c: number, d: number) => void;
    readonly agent_stop: (a: number) => void;
    readonly install_panic_hook: () => void;
    readonly intounderlyingbytesource_autoAllocateChunkSize: (a: number) => number;
    readonly intounderlyingbytesource_cancel: (a: number) => void;
    readonly intounderlyingbytesource_pull: (a: number, b: any) => any;
    readonly intounderlyingbytesource_start: (a: number, b: any) => void;
    readonly intounderlyingbytesource_type: (a: number) => number;
    readonly intounderlyingsink_abort: (a: number, b: any) => any;
    readonly intounderlyingsink_close: (a: number) => any;
    readonly intounderlyingsink_write: (a: number, b: any) => any;
    readonly intounderlyingsource_cancel: (a: number) => void;
    readonly intounderlyingsource_pull: (a: number, b: any) => any;
    readonly start: (a: any) => [number, number, number];
    readonly wasm_bindgen_7260969506e07bfa___convert__closures_____invoke___js_sys_cd3544bdccff795d___Function_fn_wasm_bindgen_7260969506e07bfa___JsValue_____wasm_bindgen_7260969506e07bfa___sys__Undefined___js_sys_cd3544bdccff795d___Function_fn_wasm_bindgen_7260969506e07bfa___JsValue_____wasm_bindgen_7260969506e07bfa___sys__Undefined_______true_: (a: number, b: number, c: any, d: any) => void;
    readonly wasm_bindgen_7260969506e07bfa___convert__closures_____invoke___wasm_bindgen_7260969506e07bfa___JsValue__core_6a51abefd5362b2___result__Result_____wasm_bindgen_7260969506e07bfa___JsError___true_: (a: number, b: number, c: any) => [number, number];
    readonly wasm_bindgen_7260969506e07bfa___convert__closures_____invoke___web_sys_a91fc9f0c8551df3___features__gen_MessageEvent__MessageEvent______true_: (a: number, b: number, c: any) => void;
    readonly __wbindgen_malloc: (a: number, b: number) => number;
    readonly __wbindgen_realloc: (a: number, b: number, c: number, d: number) => number;
    readonly __wbindgen_free: (a: number, b: number, c: number) => void;
    readonly __wbindgen_exn_store: (a: number) => void;
    readonly __externref_table_alloc: () => number;
    readonly __wbindgen_externrefs: WebAssembly.Table;
    readonly __wbindgen_destroy_closure: (a: number, b: number) => void;
    readonly __externref_table_dealloc: (a: number) => void;
    readonly __wbindgen_start: () => void;
}

export type SyncInitInput = BufferSource | WebAssembly.Module;

/**
 * Instantiates the given `module`, which can either be bytes or
 * a precompiled `WebAssembly.Module`.
 *
 * @param {{ module: SyncInitInput }} module - Passing `SyncInitInput` directly is deprecated.
 *
 * @returns {InitOutput}
 */
export function initSync(module: { module: SyncInitInput } | SyncInitInput): InitOutput;

/**
 * If `module_or_path` is {RequestInfo} or {URL}, makes a request and
 * for everything else, calls `WebAssembly.instantiate` directly.
 *
 * @param {{ module_or_path: InitInput | Promise<InitInput> }} module_or_path - Passing `InitInput` directly is deprecated.
 *
 * @returns {Promise<InitOutput>}
 */
export default function __wbg_init (module_or_path?: { module_or_path: InitInput | Promise<InitInput> } | InitInput | Promise<InitInput>): Promise<InitOutput>;
