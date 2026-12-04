"""Stable errors. Never include driver messages or request contents."""

MESSAGES = {
    "INVALID_CONFIG": "The configuration is invalid.",
    "INVALID_REQUEST": "The request is invalid.",
    "PROFILE_BUSY": "Another process owns this data directory.",
    "PROFILE_DOWNGRADE_BLOCKED": "This profile used a newer browser. A matching recovery decision is required.",
    "SESSION_BUSY": "A browser operation is already active.",
    "SESSION_CLOSED": "The session is closed.",
    "RELEASE_INVALID": "The selected release failed verification.",
    "MAINTENANCE_REQUIRED": "Maintenance is incomplete. Recover before browsing.",
    "ACQUISITION_FAILED": "The selected download or archive failed verification.",
    "RELEASE_EXISTS": "This release directory already exists. Choose a new release ID.",
    "BACKUP_FAILED": "The profile backup failed verification. No recovery is approved.",
    "NO_RECOVERY": "No unused recovery pair is available.",
    "RECOVERY_CONFIRMATION_REQUIRED": "Recovery requires explicit acceptance of the backup's point in time.",
    "UNSUPPORTED_PLATFORM": "This release is not validated for this platform.",
    "INCOMPATIBLE_DRIVER": "The driver does not match the reviewed adaptation.",
    "BLOCKER_SETUP_REQUIRED": "Explicit blocker setup is required before browsing.",
    "BLOCKER_INSTALL_FAILED": "Chrome could not load the bundled uBlock Origin Lite package.",
    'BLOCKER_POLICY_REQUIRED': 'No enabled Store blocker found. Automatic Windows policy provisioning requires this extension ID to be explicitly allowed.',
    'BLOCKER_POLICY_WRITE': 'Windows did not permit provisioning uBlock Origin Lite in the current user Chrome policy.',
    'BLOCKER_POLICY_CONFLICT': 'Existing or concurrently changed Chrome policy prevents a safe current-user Store installation.',
    'BLOCKER_POLICY_INEFFECTIVE': 'Chrome did not apply the current-user Store installation entry.',
    'BLOCKER_POLICY_ROLLBACK': 'Windows did not permit reverting the installer’s current-user Store entry after setup failed.',
    'BLOCKER_MIGRATION_FAILED': 'Could not transfer and verify the previous blocker settings.',
    "BLOCKER_POLICY_DENIED": "Chrome policy blocks uBlock Origin Lite. No alternate installation was attempted.",
    "BLOCKER_POLICY_UNAVAILABLE": "Chrome did not report a usable extension policy.",
    "BLOCKER_POLICY_SOURCE": "The selected extension source is not the official Chrome Web Store package.",
    "BLOCKER_PROVIDER_CHANGED": "The profile and its effective blocker installation policy differ. Setup has not replaced the existing provider.",
    "BLOCKER_STORE_TIMEOUT": "Chrome did not register the official Store package within the startup deadline. Check policy and Store connectivity.",
    "BLOCKER_DISABLED": "Chrome reports that the Store blocker is not enabled.",
    "BLOCKER_PERMISSIONS": "The Store blocker does not have the required site access.",
    "BLOCKER_SETTINGS_UNAVAILABLE": "Chrome did not permit or complete inspection of the installed blocker settings.",
    "BLOCKER_UNAVAILABLE": "The selected blocker failed validation.",
    "BROWSER_ERROR": "The browser operation failed. Request contents are omitted.",
    "TIMEOUT": "The operation exceeded its deadline. It was not retried.",
    "STALE_REFERENCE": "The reference is no longer valid. Request a new snapshot.",
    "STALE_IMAGE": "The image is no longer valid. Request a new viewport screenshot.",
    "VERIFICATION_LIMIT": "The verification budget ended. Ask the user to resolve the check.",
    "VERIFICATION_SCOPE": "Verification input is not allowed on this page. Request a screenshot.",
    "TAB_NOT_FOUND": "The requested tab is not available.",
    "TAB_LIMIT": "The session tab limit was reached.",
    "UNSUPPORTED": "This operation is not supported in this build.",
    "CONTENT_LIMIT": "The document exceeds the supported extraction limit. No partial article was returned.",
    "CHALLENGE_REQUIRED": "Site verification is incomplete. The site is paused. No retry was made.",
    "ACCESS_DENIED": "The site denied access. Inspect the image and report the block; do not repeat the request.",
    "AUTH_REQUIRED": "This page requires sign-in. Other public pages on this site remain available.",
    "CONSENT_REQUIRED": "The site requires user consent. No consent was submitted.",
    "MANUAL_ACCESS": "The browser is held for manual use. Return control with headless mode before automation.",
}


class StealthishError(Exception):
    def __init__(self, code: str, *, message: str | None = None, data: dict | None = None):
        self.code = code
        self.data = data or {}
        super().__init__(message or MESSAGES.get(code, "The operation failed."))


class StartupError(StealthishError):
    """A session could not start. The caller must not submit browsing requests."""
