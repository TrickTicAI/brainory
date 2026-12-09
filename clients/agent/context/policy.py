"""Refresh owner policy through the authenticated, already enrolled source."""
from capture.transport import ClientError

VERSION = 'memory.client-recall-policy/v1'


def negotiated_policy(client, entry, session_id=None):
    try:
        value = client.request('/recall-policy/sources/' + entry['source_id'])
    except ClientError as error:
        if error.status in {404, 501}:
            return None  # Older services retain their existing local opt-in.
        raise
    if (not isinstance(value, dict) or value.get('version') != VERSION
            or value.get('binding_id') != client.config.get('binding_id')
            or value.get('source_id') != entry['source_id']
            or value.get('observation_id') != entry['observation_id']
            or value.get('session_id') != (session_id or entry['session_id'])
            or type(value.get('revision')) is not int or value['revision'] < 1
            or type(value.get('configured')) is not bool):
        raise ClientError('invalid_response')
    if not value['configured']:
        return None
    config = value.get('recall_composition')
    if (not isinstance(config, dict) or config.get('mode') not in {'enabled', 'off'}
            or not isinstance(config.get('repository'), str) or not config['repository']
            or any(type(config.get(k)) is not int or not 512 <= config[k] <= 8000
                   for k in ('max_bytes', 'max_tokens'))):
        raise ClientError('invalid_response')
    return value
