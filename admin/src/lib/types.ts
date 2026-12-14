// What the server sends to both dashboards.

export interface LoginResponse {
  // Absent when the server keeps the session in an HttpOnly cookie
  sessionId?: string;
  cookieSession?: boolean;
  expiresAt: string;
  user: {
    id: string;
    email: string;
    isAdmin: boolean;
  };
  mustChangePassword?: boolean;
}

export interface Device {
  id: string;
  name: string;
  type: string;
  createdAt: string;
  lastSeenAt: string | null;
  isActive: boolean;
}
