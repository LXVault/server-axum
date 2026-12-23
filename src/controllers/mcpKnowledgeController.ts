import type { NextFunction, Request, Response } from 'express';
import * as db from '../config/db.js';
import { recordAudit } from '../utils/audit.js';
import { insertChunks } from '../utils/chunkStore.js';
import { getCoverage } from '../utils/embeddingCoverage.js';
import { embedText, toVectorLiteral, normalizeModelName } from '../utils/embeddings.js';
import { ingestFile, ALLOWED_EXTENSIONS, isAllowedFilename } from '../utils/fileIngest.js';
import { assertProjectWrite } from '../utils/tokenAccess.js';
import { getDecryptedOpenRouterKey, missingKeyMessage } from '../utils/userKeys.js';

const NO_KEY_MESSAGE = missingKeyMessage('using semantic search');

/**
 * Fetch a project's currently selected embedding model, in the canonical
 * spelling used by the model_name column.
 */
async function getProjectModel(projectId: string): Promise<string | null> {
  const { rows } = await db.query<{ embedding_model: string | null }>(
    `SELECT embedding_model FROM documents WHERE id = $1`,
    [projectId]
  );
  return rows[0] ? normalizeModelName(rows[0].embedding_model) : null;
}

/**
 * POST /api/mcp/search  (API-token auth)
 * Body: { query, limit? }
 * Semantic search: embeds the query with the project's model (using the acting
 * user's own OpenRouter key) and ranks chunks by cosine similarity. Audited.
 */
export async function search(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { tokenId, userId, projectId } = req.apiToken!;
    const { query, limit } = (req.body || {}) as { query?: unknown; limit?: unknown };

    if (!query || !String(query).trim()) {
      return res.status(400).json({ error: 'query is required' });
    }
    // parseInt coerces its argument to a string, so a non-string limit behaves
    // exactly as it did before the migration.
    const max = Math.min(Math.max(parseInt(limit as string, 10) || 5, 1), 25);
    const term = String(query).trim();

    const apiKey = await getDecryptedOpenRouterKey(userId);
    if (!apiKey) return res.status(412).json({ error: NO_KEY_MESSAGE });

    const model = await getProjectModel(projectId);
    const queryVector = await embedText({ apiKey, model, input: term });

    // Exact KNN by cosine distance. Joining on model_name is what keeps the
    // comparison well defined: vectors from two models have different
    // dimensions and are not comparable, so only this model's rows take part.
    const { rows } = await db.query(
      `SELECT c.id, c.chunk_index, c.content,
              1 - (e.embedding <=> $2::vector) AS score
       FROM document_chunks c
       JOIN document_chunk_embeddings e
         ON e.chunk_id = c.id AND e.model_name = $3
       WHERE c.document_id = $1
       ORDER BY e.embedding <=> $2::vector
       LIMIT $4`,
      [projectId, toVectorLiteral(queryVector), model, max]
    );

    // An empty result has two very different causes. Coverage separates them,
    // so the caller can say "nothing matched" or "this knowledge base is not
    // embedded with the model the project currently uses" rather than guessing.
    const coverage = await getCoverage(projectId, model);

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.search',
      resourceTable: 'documents',
      resourceId: projectId,
      details: { query: term, model, results: rows.length },
    });

    return res.json({
      query: term,
      model,
      results: rows,
      total: rows.length,
      coverage: {
        searchable_chunks: coverage.embedded,
        total_chunks: coverage.total,
        chunks_awaiting_embedding: coverage.pending,
      },
    });
  } catch (err) {
    return next(err);
  }
}

/**
 * POST /api/mcp/knowledge  (API-token auth)
 * Body: { content }
 * Embeds the text with the project's model (using the acting user's OpenRouter
 * key) and stores it as a new chunk. Audited against the acting user + token.
 *
 * Requires write access: the owner, or an 'editor' or 'admin' member.
 */
export async function addKnowledge(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { tokenId, userId, projectId } = req.apiToken!;
    const { content } = (req.body || {}) as { content?: unknown };

    if (!content || !String(content).trim()) {
      return res.status(400).json({ error: 'content is required' });
    }
    const text = String(content).trim();

    // Authorise before spending anything. embedText below bills the acting
    // user's own OpenRouter credits, so a read-only token has to be refused
    // here — checking after the call would let it burn credits first.
    await assertProjectWrite(projectId, userId);

    const apiKey = await getDecryptedOpenRouterKey(userId);
    if (!apiKey) return res.status(412).json({ error: NO_KEY_MESSAGE });

    const model = await getProjectModel(projectId);
    const vector = await embedText({ apiKey, model, input: text });

    // Content and vector are separate rows, written together so a chunk is
    // never stored without the embedding this request just paid for.
    const [stored] = await db.withTransaction((client) =>
      insertChunks(client, {
        projectId,
        fileId: null,
        modelName: model,
        chunks: [{ content: text, vector }],
      })
    );
    const chunk = {
      id: stored.id,
      chunk_index: stored.chunk_index,
      content: text,
      created_at: stored.created_at,
      embedding_model: model,
    };

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.add_knowledge',
      resourceTable: 'document_chunks',
      resourceId: chunk.id,
      details: { chunk_index: chunk.chunk_index, model, length: text.length },
    });

    return res.status(201).json({ chunk });
  } catch (err) {
    return next(err);
  }
}

/**
 * POST /api/mcp/files  (API-token auth, owner/editor/admin)
 * Body: { filename, content? , contentBase64? }
 * Uploads a knowledge file to the token's bound project. Text files (.md/.txt)
 * may be sent as `content`; binary files (.pdf) must be sent as base64 in
 * `contentBase64`. The file is chunked, embedded with the project's model using
 * the acting user's OpenRouter key, and stored. Owner/admin enforced from the
 * token — never from arguments.
 */
export async function uploadFile(
  req: Request,
  res: Response,
  next: NextFunction
): Promise<void | Response> {
  try {
    const { userId, tokenId, projectId } = req.apiToken!;
    const { filename, content, contentBase64 } = (req.body || {}) as {
      filename?: unknown;
      content?: unknown;
      contentBase64?: unknown;
    };

    if (!filename || !String(filename).trim()) {
      return res.status(400).json({ error: 'filename is required' });
    }
    const name = String(filename).trim();
    if (!isAllowedFilename(name)) {
      return res
        .status(400)
        .json({ error: `Unsupported file type. Allowed: ${ALLOWED_EXTENSIONS.join(', ')}` });
    }
    if (!content && !contentBase64) {
      return res
        .status(400)
        .json({ error: 'Provide file contents as "content" (text) or "contentBase64"' });
    }

    // Decode to a buffer. Base64 wins when both are present.
    let buffer: Buffer;
    if (contentBase64) {
      try {
        buffer = Buffer.from(String(contentBase64), 'base64');
      } catch {
        return res.status(400).json({ error: 'contentBase64 is not valid base64' });
      }
    } else {
      buffer = Buffer.from(String(content), 'utf8');
    }

    await assertProjectWrite(projectId, userId);

    const apiKey = await getDecryptedOpenRouterKey(userId);
    if (!apiKey) return res.status(412).json({ error: NO_KEY_MESSAGE });

    const model = await getProjectModel(projectId);
    const file = await ingestFile({
      projectId,
      userId,
      apiKey,
      model,
      filename: name,
      buffer,
    });

    await recordAudit({
      userId,
      tokenId,
      actionType: 'mcp.upload_file',
      resourceTable: 'document_files',
      resourceId: file.id,
      details: { filename: file.filename, chunks: file.chunk_count, model },
    });

    return res.status(201).json({ file });
  } catch (err) {
    return next(err);
  }
}
