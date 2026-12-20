#pragma once
// ESP-SR public headers include this ROM header when targeting ESP32-S3, but
// the direct function-table adapters do not call it. Native archive members
// that require cache ROM entry points use their precompiled declarations.
