// SPDX-FileCopyrightText: 2026 Alexey Zhokhov
// SPDX-License-Identifier: Apache-2.0

declare namespace chrome {
  interface Event<Listener> {
    addListener(listener: Listener): void;
  }

  namespace runtime {
    const id: string;
    const lastError: { message?: string } | undefined;

    interface Port {
      onDisconnect: Event<() => void>;
      onMessage: Event<(message: unknown) => void>;
      disconnect(): void;
      postMessage(message: unknown): void;
    }

    interface MessageSender {
      id?: string;
      url?: string;
      tab?: tabs.Tab;
      frameId?: number;
      documentId?: string;
    }

    type MessageListener = (
      message: unknown,
      sender: MessageSender,
      sendResponse: (response?: unknown) => void,
    ) => boolean | void;

    const onMessage: Event<MessageListener>;
    function connectNative(application: string): Port;
    function sendMessage(message: unknown): Promise<unknown>;
  }

  namespace alarms {
    const onAlarm: Event<(alarm: { name: string }) => void>;
    function get(name: string): Promise<{ name: string } | undefined>;
    function create(name: string, alarmInfo: { periodInMinutes: number }): Promise<void> | void;
  }

  namespace storage {
    interface StorageArea {
      get(keys: string | string[] | null): Promise<Record<string, unknown>>;
      set(items: Record<string, unknown>): Promise<void>;
      remove(keys: string | string[]): Promise<void>;
    }

    const local: StorageArea;
    const session: StorageArea;
  }

  namespace cookies {
    interface Cookie {
      name: string;
      value: string;
      domain?: string;
      path?: string;
      storeId?: string;
      partitionKey?: { topLevelSite?: string; hasCrossSiteAncestor?: boolean };
    }

    const onChanged: Event<(change: { cookie: Cookie }) => void>;
    function get(details: { url: string; name: string }): Promise<Cookie | null>;
    function getAll(details: { url: string }): Promise<Cookie[]>;
  }

  namespace tabs {
    interface Tab {
      id?: number;
      url?: string;
      incognito?: boolean;
      active?: boolean;
    }

    interface QueryInfo {
      url?: string | string[];
    }

    interface SendMessageOptions {
      frameId?: number;
    }

    function get(tabId: number): Promise<Tab>;
    function query(queryInfo: QueryInfo): Promise<Tab[]>;
    function reload(tabId: number): Promise<void>;
    function sendMessage(tabId: number, message: unknown, options?: SendMessageOptions): Promise<unknown>;
  }

  namespace scripting {
    interface InjectionTarget {
      tabId: number;
      frameIds?: number[];
      allFrames?: boolean;
    }

    interface InjectionResult<Result = unknown> {
      frameId?: number;
      result?: Result;
    }

    interface ScriptInjection<Args extends unknown[], Result> {
      target: InjectionTarget;
      func: (...args: Args) => Result;
      args?: Args;
    }

    function executeScript<Args extends unknown[], Result>(
      injection: ScriptInjection<Args, Result>,
    ): Promise<Array<InjectionResult<Result>>>;
  }

  namespace webRequest {
    interface Header {
      name: string;
      value?: string;
    }

    interface RequestDetails {
      requestId: string;
      url: string;
      method: string;
      tabId: number;
      frameId: number;
      documentId?: string;
      initiator?: string;
      requestHeaders?: Header[];
    }

    interface RequestBodyDetails extends RequestDetails {
      requestBody?: { raw?: Array<{ bytes?: ArrayBuffer; file?: string }> };
    }

    interface CompletedDetails extends RequestDetails {
      statusCode: number;
    }

    interface RequestEvent<Details> {
      addListener(listener: (details: Details) => void, filter: { urls: string[] }): void;
    }

    const onCompleted: RequestEvent<CompletedDetails>;
    const onBeforeRedirect: RequestEvent<RequestDetails>;
    const onErrorOccurred: RequestEvent<RequestDetails>;

    const onBeforeRequest: {
      addListener(
        listener: (details: RequestBodyDetails) => void,
        filter: { urls: string[] },
        extraInfoSpec: ["requestBody"],
      ): void;
    };

    const onBeforeSendHeaders: {
      addListener(
        listener: (details: RequestDetails) => void,
        filter: { urls: string[] },
        extraInfoSpec: Array<"requestHeaders" | "extraHeaders">,
      ): void;
    };
  }

  namespace declarativeNetRequest {
    interface Rule {
      id: number;
      priority: number;
      action: {
        type: "modifyHeaders";
        requestHeaders: Array<{ header: string; operation: "set"; value: string }>;
      };
      condition: {
        initiatorDomains: string[];
        regexFilter: string;
        resourceTypes: "xmlhttprequest"[];
      };
    }

    function updateSessionRules(options: {
      removeRuleIds: number[];
      addRules?: Rule[];
    }): Promise<void>;
  }
}
