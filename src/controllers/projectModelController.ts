import type { NextFunction, Request, Response } from 'express';
import * as db from '../config/db.js';
import { isUuid, loadAccess } from '../utils/documentAccess.js';
import { canAdminister } from '../utils/roles.js';
import { recordAudit } from '../utils/audit.js';
import {
  EMBEDDING_MODELS,
  isConventionalModelId,
  normalizeModelName,
  embedText,
  toVectorLiteral,
} from '../utils/embeddings.js';
import { getCoverage, listStoredModels, type StoredModel } from '../utils/embeddingCoverage.js';
import { getDecryptedOpenRouterKey, missingKeyMessage } from '../utils/userKeys.js';

/** The model payload shared by the read and write endpoints. */
interface ModelPayload {
  model: string | null;
  models: readonly string[];
  coverage: { total: number; embedded: number; pending: number };
  storedModels: StoredModel[];
}

// Ceiling on one backfill request. Each chunk costs a round trip to OpenRouter,
// so an unbounded call on a large project would hold the connection open for
// minutes and time out behind a proxy. The response reports what is left, and
// the caller repeats until nothing is pending.
export const BACKFILL_BATCH_LIMIT = 100;

const NO_KEY_MESSAGE = missingKeyMessage('generating embeddings');

/**
 * Assemble the model payload shared by the read and write endpoints: the
 * selected model, how much of the knowledge base that model can search, and
 * every model the project already holds vectors for.
 *
 * The stored list is what makes a switch legible as reversible: a model in it
 * can be returned to at no cost, because its vectors were never discarded.
 */
async function buildModelPayload(
  projectId: string,
  selectedModel: string | null
): Promise<ModelPayload> {
  const model = normalizeModelName(selectedModel);
  const [coverage, storedModels] = await Promise.all([
    getCoverage(projectId, model),
    listStoredModels(projectId),
  ]);

  return {
    model,
    models: EMBEDDING_MODELS,
    coverage: {
      total: coverage.total,
      embedded: coverage.embedded,
      pending: coverage.pending,
    },
    storedModels,
  };
}

/**
 * GET /api/documents/:id/embedding-model (protected)
 * Returns the project's current model, its coverage, the models already
 * embedded, the selectable list, and whether the caller may change it.
 */
export async function getEmbeddingModel(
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

    const payload = await buildModelPayload(id, access.document.embedding_model);
    return res.json({ ...payload, canConfigure: canAdminister(access.isOwner, access.memberRole) });
  } catch (err) {
    return next(err);
  }
}

/**
 * PUT /api/documents/:id/embedding-model (protected, owner/admin only)
 * Body: { model }
 *
 * Changing the model is non-destructive: nothing already embedded is deleted,
 * so switching back is free. Chunks with no vector for the new model are simply
 * not searchable yet, which the returned coverage reports.
 */
export async function setEmbeddingModel(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { id } = req.params;
    if (!isUuid(id)) return res.status(400).json({ error: 'Invalid project id' });

    const requested = req.body && typeof req.body.model === 'string' ? req.body.model : '';
    if (!isConventionalModelId(requested)) {
      return res.status(400).json({
        error:
          'model must be a provider-namespaced OpenRouter model id of the form ' +
          'platform/model, for example openai/text-embedding-3-small',
      });
    }
    // Lower-cased before the write, so one model never gains a second spelling.
    const model = normalizeModelName(requested);

    const access = await loadAccess(id, req.user!.id);
    if (!access) return res.status(404).json({ error: 'Project not found' });
    if (!canAdminister(access.isOwner, access.memberRole)) {
      return res.status(403).json({
        error: 'Only the project owner or an admin can change the embedding model',
      });
    }

    const { rows } = await db.query<{ id: string; embedding_model: string | null }>(
      `UPDATE documents
       SET embedding_model = $2, updated_at = CURRENT_TIMESTAMP
       WHERE id = $1
       RETURNING id, embedding_model`,
      [id, model]
    );

    await recordAudit({
      userId: req.user!.id,
      actionType: 'documents.set_embedding_model',
      resourceTable: 'documents',
      resourceId: id,
      details: { from: normalizeModelName(access.document.embedding_model), to: model },
    });

    const payload = await buildModelPayload(id, rows[0].embedding_model);
    return res.json({ ...payload, canConfigure: true });
  } catch (err) {
    return next(err);
  }
}

/**
 * POST /api/documents/:id/embeddings/backfill (protected, owner/admin only)
 *
 * Embeds the chunks that have no vector for the project's current model, using
 * the caller's own OpenRouter key. Idempotent and resumable: it only ever adds
 * rows, and it stops at BACKFILL_BATCH_LIMIT so a large project is covered by
 * repeating the call rather than by one request that never returns.
 */
export async function backfillEmbeddings(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { id } = req.params;
    if (!isUuid(id)) return res.status(400).json({ error: 'Invalid project id' });

    const access = await loadAccess(id, req.user!.id);
    if (!access) return res.status(404).json({ error: 'Project not found' });
    if (!canAdminister(access.isOwner, access.memberRole)) {
      return res.status(403).json({
        error: 'Only the project owner or an admin can generate embeddings',
      });
    }

    const model = normalizeModelName(access.document.embedding_model);
    if (!model) {
      return res.status(400).json({
        error: 'This project has no usable embedding model set',
      });
    }

    const apiKey = await getDecryptedOpenRouterKey(req.user!.id);
    if (!apiKey) return res.status(412).json({ error: NO_KEY_MESSAGE });

    const { rows: pending } = await db.query<{ id: string; content: string }>(
      `SELECT c.id, c.content
         FROM document_chunks c
         LEFT JOIN document_chunk_embeddings e
                ON e.chunk_id = c.id AND e.model_name = $2
        WHERE c.document_id = $1
          AND e.chunk_id IS NULL
        ORDER BY c.chunk_index ASC
        LIMIT $3`,
      [id, model, BACKFILL_BATCH_LIMIT]
    );

    // Embed outside any transaction: these are slow network calls and holding a
    // connection across them is what the ingestion path already avoids.
    const embedded: Array<{ id: string; vector: number[] }> = [];
    const failed: Array<{ id: string }> = [];
    for (const chunk of pending) {
      try {
        // eslint-disable-next-line no-await-in-loop
        const vector = await embedText({ apiKey, model, input: chunk.content });
        embedded.push({ id: chunk.id, vector });
      } catch (embedErr) {
        // Record and stop. A repeated failure is usually the key or the model,
        // so continuing would spend the user's credits on the same error. The
        // message is kept for the response's own use; it is logged rather than
        // returned, because it is OpenRouter's wording and not this
        // application's.
        console.error(
          `[backfill] project ${id} model ${model}: ${(embedErr as Error).message}`
        );
        failed.push({ id: chunk.id });
        break;
      }
    }

    if (embedded.length > 0) {
      await db.withTransaction(async (client) => {
        for (const row of embedded) {
          // eslint-disable-next-line no-await-in-loop
          await client.query(
            `INSERT INTO document_chunk_embeddings (chunk_id, model_name, embedding, dimensions)
             VALUES ($1, $2, $3::vector, $4)
             ON CONFLICT (chunk_id, model_name) DO NOTHING`,
            [row.id, model, toVectorLiteral(row.vector), row.vector.length]
          );
        }
      });
    }

    await recordAudit({
      userId: req.user!.id,
      actionType: 'documents.backfill_embeddings',
      resourceTable: 'documents',
      resourceId: id,
      details: { model, embedded: embedded.length, failed: failed.length },
    });

    const payload = await buildModelPayload(id, model);

    // Nothing embedded and something failed means the first call already broke,
    // so report that it broke without reporting what OpenRouter said. The
    // upstream message is in the log; the response gets this application's own
    // wording, because a reflected upstream body is a way to read somebody
    // else's error page through this endpoint.
    if (embedded.length === 0 && failed.length > 0) {
      return res.status(502).json({
        error:
          'Could not generate embeddings. The embedding provider rejected the ' +
          'request — check that your OpenRouter API key is valid and that the ' +
          'project\'s model is one that provider serves.',
        ...payload,
      });
    }

    return res.json({
      embedded: embedded.length,
      failed,
      ...payload,
    });
  } catch (err) {
    return next(err);
  }
}

/**
 * DELETE /api/documents/:id/embeddings/:model (protected, owner/admin only)
 *
 * Drops every vector a project holds for one model. Nothing does this on its
 * own: a model switch keeps the old vectors precisely so it can be undone, and
 * reclaiming that space is a deliberate act. The model currently selected
 * cannot be dropped, since that would leave the project unsearchable.
 */
export async function deleteModelEmbeddings(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { id } = req.params;
    if (!isUuid(id)) return res.status(400).json({ error: 'Invalid project id' });

    const model = normalizeModelName(req.params.model);
    if (!model) return res.status(400).json({ error: 'Invalid model name' });

    const access = await loadAccess(id, req.user!.id);
    if (!access) return res.status(404).json({ error: 'Project not found' });
    if (!canAdminister(access.isOwner, access.memberRole)) {
      return res.status(403).json({
        error: 'Only the project owner or an admin can delete embeddings',
      });
    }

    if (model === normalizeModelName(access.document.embedding_model)) {
      return res.status(409).json({
        error:
          'That model is the one this project currently searches with. Select a ' +
          'different model first if you want to remove its embeddings.',
      });
    }

    const { rowCount } = await db.query(
      `DELETE FROM document_chunk_embeddings e
        USING document_chunks c
        WHERE e.chunk_id = c.id
          AND c.document_id = $1
          AND e.model_name = $2`,
      [id, model]
    );

    if (rowCount === 0) {
      return res.status(404).json({ error: 'This project holds no embeddings for that model' });
    }

    await recordAudit({
      userId: req.user!.id,
      actionType: 'documents.delete_model_embeddings',
      resourceTable: 'document_chunk_embeddings',
      resourceId: id,
      details: { model, removed: rowCount },
    });

    const payload = await buildModelPayload(id, access.document.embedding_model);
    return res.json({ removed: rowCount, ...payload });
  } catch (err) {
    return next(err);
  }
}

