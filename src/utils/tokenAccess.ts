import { loadAccess } from './documentAccess.js';
import { canAdminister } from './roles.js';
import { httpError, type DocumentAccess } from '../types/http.js';

/**
 * Resolve the token's project and the token user's standing in it.
 *
 * SECURITY: the caller's role is resolved ENTIRELY from server-side data — the
 * user + project bound to the presented API token — never from tool arguments.
 * This means a prompt-injected tool call cannot escalate privileges or target
 * a different project: the LLM has no way to assert "I am an admin" or to point
 * the mutation at someone else's project.
 *
 * Both guards below are built on this, so they cannot disagree about who the
 * caller is. Throws 404 when the project does not exist.
 */
async function loadTokenAccess(projectId: string, userId: string): Promise<DocumentAccess> {
  const access = await loadAccess(projectId, userId);
  if (!access) throw httpError('Project not found', 404);
  return access;
}

/**
 * Authorisation guard for MCP tools that WRITE to the project — adding
 * knowledge, uploading files, changing the title or description.
 *
 * Throws 403 unless the token's user is the owner, or a member with the
 * 'editor' or 'admin' role. A 'viewer' token cannot reach a write tool.
 */
export async function assertProjectWrite(projectId: string, userId: string): Promise<DocumentAccess> {
  const access = await loadTokenAccess(projectId, userId);
  if (!access.canEdit) {
    throw httpError(
      'Forbidden: writing requires the project owner, or an editor or admin role',
      403
    );
  }
  return access;
}

/**
 * Authorisation guard for MCP tools that ADMINISTER the project — granting or
 * changing a member's role.
 *
 * Stricter than assertProjectWrite on purpose: handing role management to an
 * editor would let an editor promote themselves to admin. Throws 403 unless
 * the token's user is the owner or a member with the 'admin' role.
 */
export async function assertProjectAdmin(projectId: string, userId: string): Promise<DocumentAccess> {
  const access = await loadTokenAccess(projectId, userId);
  if (!canAdminister(access.isOwner, access.memberRole)) {
    throw httpError('Forbidden: you must be the project owner or an admin', 403);
  }
  return access;
}
