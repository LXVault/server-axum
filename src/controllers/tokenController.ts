import type { NextFunction, Request, Response } from 'express';
import * as db from '../config/db.js';
import { generateRawToken, hashToken } from '../utils/apiToken.js';
import { isUuid, loadAccess } from '../utils/documentAccess.js';

// How long a freshly issued or rotated project token stays valid. A token is
// revocable by hand at any time; this is the ceiling for one nobody revokes.
const TOKEN_TTL_DAYS = 90;

/**
 * GET /api/tokens (protected)
 * Lists the metadata of every project token the caller owns. Never returns the
 * raw token value (that is only shown once, at generation time).
 */
export async function listTokens(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { rows } = await db.query(
      `SELECT t.id,
              t.project_id,
              d.title AS project_title,
              t.token_name,
              t.is_active,
              t.expires_at,
              t.last_used_at,
              t.created_at
       FROM api_tokens t
       JOIN documents d ON d.id = t.project_id
       WHERE t.user_id = $1
       ORDER BY t.created_at DESC`,
      [req.user!.id]
    );
    return res.json({ tokens: rows, total: rows.length });
  } catch (err) {
    return next(err);
  }
}

/**
 * GET /api/documents/:id/token (protected)
 * Returns metadata about the caller's token for this project, if one exists.
 */
export async function getProjectToken(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { id } = req.params;
    if (!isUuid(id)) return res.status(400).json({ error: 'Invalid project id' });

    const access = await loadAccess(id, req.user!.id);
    if (!access) return res.status(404).json({ error: 'Project not found' });
    if (!access.isOwner && !access.isMember) {
      return res.status(403).json({ error: 'You do not have access to this project' });
    }

    const { rows } = await db.query(
      `SELECT id, project_id, token_name, is_active, expires_at, last_used_at, created_at
       FROM api_tokens
       WHERE user_id = $1 AND project_id = $2`,
      [req.user!.id, id]
    );

    return res.json({ token: rows[0] || null });
  } catch (err) {
    return next(err);
  }
}

/**
 * POST /api/documents/:id/token (protected)
 * Generates — or rotates — the caller's single token for this project.
 *
 * Because each user may hold at most one token per project, calling this again
 * overwrites the previous token (the old raw value stops working immediately).
 * The new raw token is returned ONCE in the response.
 */
export async function generateProjectToken(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { id } = req.params;
    if (!isUuid(id)) return res.status(400).json({ error: 'Invalid project id' });

    const access = await loadAccess(id, req.user!.id);
    if (!access) return res.status(404).json({ error: 'Project not found' });
    if (!access.isOwner && !access.isMember) {
      return res.status(403).json({ error: 'You do not have access to this project' });
    }

    const rawToken = generateRawToken();
    const tokenHash = hashToken(rawToken);
    const tokenName =
      req.body && req.body.name && String(req.body.name).trim()
        ? String(req.body.name).trim().slice(0, 100)
        : `${access.document.title} token`;

    // One token per (user, project): rotate in place on conflict.
    // expires_at is set on issue and again on rotation, so a token is never a
    // credential that lives forever. The column already existed and the
    // requireApiToken guard already honoured it; nothing ever wrote it, which
    // is why every token behaved as though it never expired.
    const { rows } = await db.query(
      `INSERT INTO api_tokens (user_id, project_id, token_hash, token_name, is_active, expires_at)
       VALUES ($1, $2, $3, $4, TRUE, CURRENT_TIMESTAMP + $5::interval)
       ON CONFLICT (user_id, project_id)
       DO UPDATE SET token_hash   = EXCLUDED.token_hash,
                     token_name   = EXCLUDED.token_name,
                     is_active    = TRUE,
                     expires_at   = EXCLUDED.expires_at,
                     last_used_at = NULL,
                     created_at   = CURRENT_TIMESTAMP
       RETURNING id, project_id, token_name, is_active, last_used_at, expires_at, created_at`,
      [req.user!.id, id, tokenHash, tokenName, `${TOKEN_TTL_DAYS} days`]
    );

    return res.status(201).json({
      // Surface the raw token exactly once — it cannot be retrieved later.
      token: rawToken,
      tokenInfo: rows[0],
      project: { id: access.document.id, title: access.document.title },
    });
  } catch (err) {
    return next(err);
  }
}

/**
 * DELETE /api/documents/:id/token (protected)
 * Revokes (deletes) the caller's token for this project.
 */
export async function revokeProjectToken(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { id } = req.params;
    if (!isUuid(id)) return res.status(400).json({ error: 'Invalid project id' });

    const { rowCount } = await db.query(
      `DELETE FROM api_tokens WHERE user_id = $1 AND project_id = $2`,
      [req.user!.id, id]
    );
    if (rowCount === 0) {
      return res.status(404).json({ error: 'No token found for this project' });
    }
    return res.status(204).send();
  } catch (err) {
    return next(err);
  }
}

