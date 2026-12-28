/**
 * Shared bridge protocol for Swift <-> JavaScript communication
 * via WKWebView's message handler system.
 */

// JS -> Swift messages (via window.webkit.messageHandlers.bridge.postMessage)
export type JsToSwift =
  | { type: 'contentChanged'; content: string }
  | { type: 'ready' }
  | { type: 'requestAttachment'; id: string }
  | { type: 'openLink'; url: string }
  | { type: 'openNote'; id: string }
  /** Preview only: the reference in the note of a drawing whose edit button was tapped. */
  | { type: 'editDrawing'; id: string }
  | DrawToSwift;

/** What a file turned out to be. Only `drawing` and `new` get a canvas; Swift shows the rest as a picture. */
export type DrawingKind = 'drawing' | 'newer' | 'tooDetailed' | 'plain' | 'new';

/**
 * From draw.html. `token` is the one that `open` was given: ignore a message with any other.
 * Every `requestSave` with the token of what is open gets one answer: `saved`, `unchanged` or `saveFailed`.
 */
export type DrawToSwift =
  | { type: 'opened'; token: string; kind: DrawingKind }
  /** Sent only when it changes. It is false when a drawing opens. */
  | { type: 'dirty'; token: string; dirty: boolean }
  /** The PNG in base64. Unsaved to the page until Swift answers with `stored`. */
  | { type: 'saved'; token: string; reason: SaveReason; bytes: string; strokes: number }
  | { type: 'unchanged'; token: string; reason: SaveReason }
  /** The strokes are still on the canvas, and still unsaved. */
  | { type: 'saveFailed'; token: string; reason: SaveReason; error: 'tooLarge' | 'failed' }
  /** The toolbar's buttons. The page neither saves nor closes by itself. */
  | { type: 'done'; token: string }
  | { type: 'cancel'; token: string };

export type SaveReason = 'done' | 'background' | 'lock';

export interface SaveRequest {
  token: string;
  reason: SaveReason;
}

export interface StoredAnswer {
  token: string;
  /** The id of the attachment that holds the drawing now, for the `parent` of later saves */
  parentId: string;
}

export interface OpenDrawingRequest {
  /** Names this session on the canvas */
  token: string;
  /** The file in base64, or null for a new drawing */
  bytes: string | null;
  /** The id of the attachment that is edited, for the saved drawing's `parent` */
  parentId: string | null;
  /** The toolbar's words by the names of ToolbarLabels, `colourNames.black` and so on, and `canvasLabel` */
  labels: Record<string, string>;
  locale: string;
  dark: boolean;
  readOnly: boolean;
  /** Whether fingers are all there is to draw with, as far as is known */
  touchOnly: boolean;
}

/** What Swift calls on draw.html */
export interface DrawBridge {
  /** In place of what was open. Answered with `opened`. */
  open(request: OpenDrawingRequest): void;
  requestSave(request: SaveRequest): void;
  /**
   * The answers to `saved`: the file of the oldest unanswered one was stored, or wasn't. Each
   * gets one, in order. Until then the drawing counts as unsaved, and `requestSave` always
   * gets the file.
   */
  stored(answer: StoredAnswer): void;
  storeFailed(answer: { token: string }): void;
  setTheme(isDark: boolean): void;
}

/** What Swift calls on the other pages */
export interface NoteBridge {
  setContent(content: string, isDark: boolean): void;
  setTheme(isDark: boolean): void;
  setFontSize(px: number): void;
  /** `editLabel` is for a drawing that may be edited: its picture gets a button with that name. */
  resolveAttachment(id: string, dataUrl: string, editLabel?: string): void;
  /** Editors only. Hosts built before this existed never call it. */
  setReadOnly?(readOnly: boolean): void;
  /** Preview only: note ids and their titles, for resolving note links. */
  setNoteTitles?(titles: Record<string, string>): void;
}

declare global {
  interface Window {
    webkit?: {
      messageHandlers: {
        bridge: {
          postMessage(message: JsToSwift): void;
        };
      };
    };
    Android?: {
      postMessage(json: string): void;
    };
    bridge: NoteBridge | DrawBridge;
  }
}

/** Post a message to the native host. Supports iOS (WKWebView) and Android (@JavascriptInterface). */
export function postToSwift(message: JsToSwift): void {
  if (window.webkit?.messageHandlers?.bridge) {
    window.webkit.messageHandlers.bridge.postMessage(message);
    return;
  }
  if (window.Android?.postMessage) {
    window.Android.postMessage(JSON.stringify(message));
    return;
  }
}
