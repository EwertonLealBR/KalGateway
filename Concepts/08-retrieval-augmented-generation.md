# 8. Retrieval-augmented generation

## What is RAG?

Answering a question from documents you control instead of from what a model remembers. The
application retrieves the passages that matter, puts them in the prompt, and asks the model to
answer from them. The model supplies the language; the documents supply the facts.

## What are the moving parts?

1. **Ingestion**: split documents into chunks and embed each chunk.
2. **Storage**: a vector store, or any index that can return the nearest chunks to a query.
3. **Retrieval**: embed the question, find the closest chunks, often rerank them.
4. **Assembly**: fit the chosen chunks into a prompt, with instructions about how to use them.
5. **Generation**: send that prompt to a model and read the answer.
6. **Evaluation**: check that the answer is grounded in what was retrieved.

Every one of those is an application concern. None of them is a gateway concern — and that
separation is the point of this page.

## Where does a gateway fit?

At the generation step, and at the embedding step if the application embeds through a model
provider. A gateway can:

- give the application **one credential and one endpoint** for both embeddings and chat, with the
  provider keys held in one place;
- **meter and price** both calls, so the cost of retrieval shows up in the same usage table as the
  cost of generation;
- **apply content rules** to the retrieved text, because it arrives inside the prompt and the
  gateway's input guardrails read exactly that;
- **cache** an identical embedding request, which is common when the same document is embedded more
  than once;
- **fail over** the generation model when a provider is down, without the application knowing.

What a gateway cannot do is retrieve. It has no document store, no chunking, no index and no
opinion about which passages are relevant.

## What does KalGateway do today?

- `POST /v1/embeddings` is served for the OpenAI-shaped providers — `openai` and
  `openai_compatible` — and relayed unchanged. An `anthropic` model answers `501 not_implemented` on
  that endpoint, because the Messages API has no embeddings.
- Embedding calls are recorded as usage events with tokens and, when the model carries pricing, cost.
- A model that names a cache policy caches a non-streaming `200`, so a repeated embedding request
  with the same body is answered from memory.
- Input guardrails read the whole prompt, including the retrieved context inside it; output
  guardrails read a buffered answer.
- A routing model can put a second generation model behind the same name.

## What does KalGateway not do?

- Chunking, embedding in bulk, or any ingestion pipeline.
- A vector store, an index, retrieval or reranking.
- Assembling context, or deciding how many chunks fit.
- Citation tracking, grounding checks, or any judgement about whether the answer used the context.
- Anything RAG-specific in a resource kind. There is no `rag`, `collection` or `document` resource.

## What does that mean in practice?

An application that wants RAG with KalGateway does the retrieval itself and calls the gateway twice:
once to embed the query, once to answer with the retrieved text in the prompt. The gateway sees two
ordinary calls. Everything it adds — one key, limits, guardrails, cost, failover — applies to both
without any RAG-specific configuration, and nothing in the gateway needs to understand what the
chunks mean.

Next: [LLM guardrails](09-llm-guardrails.md).
