import type { Queryable } from '../config/db.js';
import { toVectorLiteral } from './embeddings.js';

// Rows per INSERT. One statement per row costs a round trip each inside an open
// transaction; one statement for a whole file would build a parameter of tens
// of megabytes at the chunk limit.
export const INSERT_BATCH_SIZE = 100;

export interface StoredChunk {
  id: string;
  chunk_index: number;
  created_at: Date;
}

/** Split a list into runs of at most `size`, in order. */
export function batchesOf<T>(items: readonly T[], size: number): T[][] {
  const batches: T[][] = [];
  for (let i = 0; i < items.length; i += size) batches.push(items.slice(i, i + size));
  return batches;
}

/**
 * Store one model's vectors for chunks that already exist. A chunk that already
 * has a vector for the model keeps it.
 *
 * @param client    A client inside a transaction.
 * @param modelName Canonical model name, already normalized.
 */
export async function insertEmbeddings(
  client: Queryable,
  modelName: string | null,
  rows: ReadonlyArray<{ chunkId: string; vector: readonly number[] }>
): Promise<void> {
  for (const batch of batchesOf(rows, INSERT_BATCH_SIZE)) {
    // eslint-disable-next-line no-await-in-loop
    await client.query(
      `INSERT INTO document_chunk_embeddings (chunk_id, model_name, embedding, dimensions)
       SELECT t.chunk_id, $2, t.embedding::vector, t.dimensions
         FROM unnest($1::uuid[], $3::text[], $4::int[]) AS t(chunk_id, embedding, dimensions)
       ON CONFLICT (chunk_id, model_name) DO NOTHING`,
      [
        batch.map((row) => row.chunkId),
        modelName,
        batch.map((row) => toVectorLiteral(row.vector)),
        batch.map((row) => row.vector.length),
      ]
    );
  }
}

/**
 * Append chunks to a project, each with its vector, numbered on from the
 * project's highest chunk_index. A chunk is never stored without its vector.
 *
 * @param client A client inside a transaction.
 * @param fileId The file the chunks came from, or null for text added directly.
 * @returns The stored chunks, in the order given.
 */
export async function insertChunks(
  client: Queryable,
  { projectId, fileId, modelName, chunks }: {
    projectId: string;
    fileId: string | null;
    modelName: string | null;
    chunks: ReadonlyArray<{ content: string; vector: readonly number[] }>;
  }
): Promise<StoredChunk[]> {
  const stored: StoredChunk[] = [];
  for (const batch of batchesOf(chunks, INSERT_BATCH_SIZE)) {
    // eslint-disable-next-line no-await-in-loop
    const { rows } = await client.query<StoredChunk>(
      `INSERT INTO document_chunks (document_id, file_id, content, chunk_index)
       SELECT $1, $2, t.content, base.next + t.position - 1
         FROM unnest($3::text[]) WITH ORDINALITY AS t(content, position),
              (SELECT COALESCE(MAX(chunk_index) + 1, 0) AS next
                 FROM document_chunks WHERE document_id = $1) AS base
       RETURNING id, chunk_index, created_at`,
      [projectId, fileId, batch.map((chunk) => chunk.content)]
    );
    // RETURNING promises no order, and each id has to meet its own vector.
    rows.sort((a, b) => a.chunk_index - b.chunk_index);
    // eslint-disable-next-line no-await-in-loop
    await insertEmbeddings(
      client,
      modelName,
      rows.map((row, i) => ({ chunkId: row.id, vector: batch[i].vector }))
    );
    stored.push(...rows);
  }
  return stored;
}
