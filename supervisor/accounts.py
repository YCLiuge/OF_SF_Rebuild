"""Keep optional client metadata out of player account credentials."""
from functools import wraps


def public_profiles(create_server):
    captcha = {"challenge_id", "answer", "account_proof"}
    inputs = {
        "/local/v1/accounts/register": {"username", "password", "nickname"} | captcha,
        "/local/v1/accounts/login": {"username", "password", "first_profile"} | captcha,
    }

    @wraps(create_server)
    def create(*args, **options):
        server = create_server(*args, **options)
        request = server.accounts.request

        @wraps(request)
        def player_request(path, body, *params, **kwargs):
            # ProfileHandler already verified the signed, unmodified request
            # body. Only the account authority's inputs affect login/creation.
            if isinstance(body, dict) and path in inputs:
                body = {key: value for key, value in body.items() if key in inputs[path]}
            return request(path, body, *params, **kwargs)

        server.accounts.request = player_request
        return server
    return create
