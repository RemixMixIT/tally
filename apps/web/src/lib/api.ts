// Thin fetch wrapper around tally's REST API. Handles cookie session + 401 redirects.

export type ApiError = { status: number; message: string };

async function request<T>(
  path: string,
  init: RequestInit = {}
): Promise<T> {
  const res = await fetch(path, {
    ...init,
    headers: {
      "Content-Type": "application/json",
      Accept: "application/json",
      ...(init.headers || {}),
    },
    credentials: "same-origin",
  });
  if (res.status === 401) {
    // Enrol and confirm must stay on Settings and show their own error.
    // Every other 401 still sends the browser to the login page.
    const stay =
      path === "/auth/2fa/enrol" || path === "/auth/2fa/confirm";
    if (!stay && !window.location.pathname.startsWith("/login")) {
      window.location.href = "/login";
    }
    let message = "unauthenticated";
    if (stay) {
      const txt = await res.text();
      if (txt) message = txt;
    }
    throw { status: 401, message } satisfies ApiError;
  }
  if (!res.ok) {
    const txt = await res.text();
    throw { status: res.status, message: txt } satisfies ApiError;
  }
  // Some endpoints return empty bodies for ok responses.
  const text = await res.text();
  return (text ? JSON.parse(text) : {}) as T;
}

async function postForm<T>(path: string, body: FormData): Promise<T> {
  const res = await fetch(path, {
    method: "POST",
    body,
    headers: { Accept: "application/json" },
    credentials: "same-origin",
  });
  if (res.status === 401) {
    if (!window.location.pathname.startsWith("/login")) {
      window.location.href = "/login";
    }
    throw { status: 401, message: "unauthenticated" } satisfies ApiError;
  }
  if (!res.ok) {
    const txt = await res.text();
    throw { status: res.status, message: txt } satisfies ApiError;
  }
  const text = await res.text();
  return (text ? JSON.parse(text) : {}) as T;
}

export const api = {
  get: <T>(path: string) => request<T>(path),
  post: <T>(path: string, body?: unknown) =>
    request<T>(path, { method: "POST", body: body ? JSON.stringify(body) : undefined }),
  postForm,
  patch: <T>(path: string, body?: unknown) =>
    request<T>(path, { method: "PATCH", body: body ? JSON.stringify(body) : undefined }),
  put: <T>(path: string, body?: unknown) =>
    request<T>(path, { method: "PUT", body: body ? JSON.stringify(body) : undefined }),
  delete: <T>(path: string) => request<T>(path, { method: "DELETE" }),
};
