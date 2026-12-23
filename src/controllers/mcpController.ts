import type { NextFunction, Request, Response } from 'express';
import * as db from '../config/db.js';
import { recordAudit } from '../utils/audit.js';
import { getCoverage } from '../utils/embeddingCoverage.js';
import { normalizeModelName } from '../utils/embeddings.js';
import { findUserByIdentifier, upsertMember } from '../utils/members.js';
import { isMemberRole, MEMBER_ROLES } from '../utils/roles.js';
import { assertProjectAdmin, assertProjectWrite } from '../utils/tokenAccess.js';

interface ProjectSummaryRow {
  id: string;
  title: string;
  summary: string | null;
  updated_at: Date;
}

/**
 * GET /api/mcp/me  (API-token auth)
 * Identifies the user and project the presented token is bound to.
 */
export async function me(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { tokenId, userId, username, projectId, projectTitle } = req.apiToken!;

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.whoami',
      resourceTable: 'documents',
      resourceId: projectId,
    });

    return res.json({
      user: { id: userId, username },
      project: { id: projectId, title: projectTitle },
      tokenId,
    });
  } catch (err) {
    return next(err);
  }
}

/**
 * GET /api/mcp/project  (API-token auth)
 * Returns details about the project the token grants access to: its selected
 * embedding model, the total chunk count, and how many of those chunks are
 * actually reachable by search with that model.
 */
export async function getProject(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { tokenId, userId, projectId } = req.apiToken!;

    const { rows } = await db.query(
      `SELECT d.id,
              d.title,
              d.summary,
              d.embedding_model,
              d.created_at,
              d.updated_at,
              COUNT(dc.id)::int AS chunk_count
       FROM documents d
       LEFT JOIN document_chunks dc ON dc.document_id = d.id
       WHERE d.id = $1
       GROUP BY d.id`,
      [projectId]
    );

    if (!rows[0]) return res.status(404).json({ error: 'Project not found' });

    // chunk_count alone is misleading: a chunk with no vector for the current
    // model is invisible to search. Report what search can actually reach so an
    // assistant can explain an empty result instead of misreporting it.
    const coverage = await getCoverage(projectId, normalizeModelName(rows[0].embedding_model));

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.get_project',
      resourceTable: 'documents',
      resourceId: projectId,
    });

    return res.json({
      project: {
        ...rows[0],
        searchable_chunk_count: coverage.embedded,
        chunks_awaiting_embedding: coverage.pending,
      },
    });
  } catch (err) {
    return next(err);
  }
}

/**
 * POST /api/mcp/projects  (API-token auth) — refused.
 *
 * A project token is minted for ONE project; that is the whole of its grant, and
 * `req.apiToken.projectId` is the only project any other tool here may touch. Creating a
 * project is not work scoped to that project, so honouring it would let a token act
 * outside the scope it was issued for — a token for project A minting projects B, C, D.
 *
 * This is deliberately NOT expressed as a role check. `canWrite` asks "may this user write
 * to this project", and writing to project A does not authorize creating project B; there
 * is no role that answers the question, and inventing one would dress a product decision
 * up as an authorization rule. Project creation happens in the web app, where a person
 * creates it, names it, and sees it. The same reasoning removes `admin` from the MCP
 * `add_member` enum: an admin grant is a thing a human confirms.
 *
 * The web app's own POST /api/documents is unchanged and still lets any signed-in user
 * create a project — that is the product's answer to the question, and this endpoint is
 * no longer a second, unattended way to ask it.
 */
export async function createProject(_req: Request, res: Response): Promise<Response> {
  return res.status(403).json({
    error:
      'A project API token cannot create a project. Create one in the web app, then ' +
      'mint a token for it from that project\'s Access Tokens page.',
  });
}

/**
 * PUT /api/mcp/project/title  (API-token auth, owner/editor/admin)
 * Body: { title }
 * Renames the token's bound project. Target project = req.apiToken.projectId
 * (never taken from arguments).
 */
export async function updateProjectTitle(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { userId, tokenId, projectId } = req.apiToken!;
    const { title } = (req.body || {}) as { title?: unknown };
    if (!title || !String(title).trim()) {
      return res.status(400).json({ error: 'title is required' });
    }

    await assertProjectWrite(projectId, userId);

    const { rows } = await db.query<ProjectSummaryRow>(
      `UPDATE documents SET title = $2, updated_at = CURRENT_TIMESTAMP
       WHERE id = $1
       RETURNING id, title, summary, updated_at`,
      [projectId, String(title).trim()]
    );

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.change_project_title',
      resourceTable: 'documents',
      resourceId: projectId,
      details: { title: rows[0].title },
    });

    return res.json({ project: rows[0] });
  } catch (err) {
    return next(err);
  }
}

/**
 * PUT /api/mcp/project/description  (API-token auth, owner/editor/admin)
 * Body: { description }
 * Updates the token's bound project description (stored as summary).
 */
export async function updateProjectDescription(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { userId, tokenId, projectId } = req.apiToken!;
    const { description } = (req.body || {}) as { description?: unknown };
    if (description === undefined || description === null) {
      return res.status(400).json({ error: 'description is required' });
    }

    await assertProjectWrite(projectId, userId);

    const summary = String(description).trim() || null;
    const { rows } = await db.query<ProjectSummaryRow>(
      `UPDATE documents SET summary = $2, updated_at = CURRENT_TIMESTAMP
       WHERE id = $1
       RETURNING id, title, summary, updated_at`,
      [projectId, summary]
    );

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.change_project_description',
      resourceTable: 'documents',
      resourceId: projectId,
      details: { length: summary ? summary.length : 0 },
    });

    return res.json({ project: rows[0] });
  } catch (err) {
    return next(err);
  }
}

/**
 * POST /api/mcp/project/members  (API-token auth, owner/admin only)
 * Body: { identifier (username or email), role? }
 * Adds (or updates the role of) a member on the token's bound project.
 */
export async function addProjectMember(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { userId, tokenId, projectId } = req.apiToken!;
    const { identifier, role = 'editor' } = (req.body || {}) as {
      identifier?: unknown;
      role?: unknown;
    };
    if (!identifier || !String(identifier).trim()) {
      return res.status(400).json({ error: 'identifier (username or email) is required' });
    }
    if (!isMemberRole(role)) {
      return res
        .status(400)
        .json({ error: `role must be one of: ${MEMBER_ROLES.join(', ')}` });
    }

    const access = await assertProjectAdmin(projectId, userId);

    const target = String(identifier).trim();
    const user = await findUserByIdentifier(target);
    if (!user) {
      return res.status(404).json({ error: `No user found matching "${target}"` });
    }
    if (user.id === access.document.owner_id) {
      return res.status(409).json({ error: 'That user already owns this project' });
    }

    const member = await upsertMember(projectId, user, role);

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.add_member',
      resourceTable: 'document_members',
      resourceId: projectId,
      details: { addedUserId: user.id, role },
    });

    return res.status(201).json({ member });
  } catch (err) {
    return next(err);
  }
}
