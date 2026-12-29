export interface PostApiTauriModelConfigOpenResponse { ok?: undefined | false | true, path?: undefined | string, opened?: undefined | 'file' | 'directory', error?: undefined | string }
export type PostApiTauriModelConfigOpenQueryDry = undefined | string
export interface PostApiTauriModelEndpointModelsResponse { ok?: undefined | false | true, url?: undefined | string, models?: undefined | { id: string, name?: undefined | string, contextWindow?: undefined | number, maxTokens?: undefined | number }[], error?: undefined | string }
export type PostApiTauriModelEndpointModelsBodyNs = undefined | string
export type PostApiTauriModelEndpointModelsBodyProfilePath = undefined | string
export type PostApiTauriModelEndpointModelsBodyBaseURL = undefined | string
export type PostApiTauriModelEndpointModelsBodyApiKey = undefined | string
export type PostApiTauriModelEndpointModelsBodyHeaders = undefined | string
export interface GetApiTauriModelPresetsResponse { ok?: undefined | false | true, source?: undefined | 'pi-ai' | 'litellm' | 'merged', fetchedAt?: undefined | string, stale?: undefined | false | true, count?: undefined | number, presets?: undefined | { [key: string]: { provider?: undefined | string, id?: undefined | string, api?: undefined | string, input?: undefined | string[], reasoning?: undefined | false | true, reasoningEfforts?: undefined | false | { [key: string]: null | string }, contextWindow?: undefined | number, maxTokens?: undefined | number } }, error?: undefined | string }
export type GetApiTauriModelPresetsQueryForce = undefined | string

export interface PostApiTauriModelConfigOpenQuery {
  dry?: PostApiTauriModelConfigOpenQueryDry
}
export interface PostApiTauriModelEndpointModelsBody {
  ns?: PostApiTauriModelEndpointModelsBodyNs
  profilePath?: PostApiTauriModelEndpointModelsBodyProfilePath
  baseURL?: PostApiTauriModelEndpointModelsBodyBaseURL
  apiKey?: PostApiTauriModelEndpointModelsBodyApiKey
  headers?: PostApiTauriModelEndpointModelsBodyHeaders
}
export interface GetApiTauriModelPresetsQuery {
  force?: GetApiTauriModelPresetsQueryForce
}
