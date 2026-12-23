import * as db from '../config/db.js';
import type { MemberRole } from '../types/http.js';

export interface UserLookupRow {
  id: string;
  username: string;
  email: string;
}

/** Find the user a member form names, by exact username or email. */
export async function findUserByIdentifier(identifier: string): Promise<UserLookupRow | null> {
  const { rows } = await db.query<UserLookupRow>(
    `SELECT id, username, email FROM users WHERE username = $1 OR email = $1`,
    [identifier]
  );
  return rows[0] || null;
}

/** Add a user to a project, or change their role if they already belong to it. */
export async function upsertMember(projectId: string, user: UserLookupRow, role: MemberRole) {
  const { rows } = await db.query<{ user_id: string; role: MemberRole; added_at: Date }>(
    `INSERT INTO document_members (document_id, user_id, role)
     VALUES ($1, $2, $3)
     ON CONFLICT (document_id, user_id)
     DO UPDATE SET role = EXCLUDED.role
     RETURNING user_id, role, added_at`,
    [projectId, user.id, role]
  );
  return { ...rows[0], username: user.username, email: user.email };
}
