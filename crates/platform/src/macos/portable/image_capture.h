/*
New BSD License

Copyright (c) 2012 Google Inc. All rights reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions are
met:

   * Redistributions of source code must retain the above copyright
notice, this list of conditions and the following disclaimer.
   * Redistributions in binary form must reproduce the above
copyright notice, this list of conditions and the following disclaimer
in the documentation and/or other materials provided with the
distribution.
   * Neither the name of Ivan Krasin nor the names of its
contributors may be used to endorse or promote products derived from
this software without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS
"AS IS" AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT
LIMITED TO, THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR
A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT
OWNER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL,
SPECIAL, EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT
LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR SERVICES; LOSS OF USE,
DATA, OR PROFITS; OR BUSINESS INTERRUPTION) HOWEVER CAUSED AND ON ANY
THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR TORT
(INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE
OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.


Adapted from go-mtpfs PR #7, commit 19ba0d9, by James Hilliard.
ArkeX: optional catalog suppression, bounded waits, typed native errors and a separate adapter ABI.
*/
#ifndef ARKEX_IMAGE_CAPTURE_H
#define ARKEX_IMAGE_CAPTURE_H
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    void *data;
    size_t data_size;
    void *response;
    size_t response_size;
    char *error;
    int error_code;
} arkex_ic_reply;

void *arkex_ic_open(uint32_t vendor, uint32_t product, uint32_t location, char **error);
arkex_ic_reply arkex_ic_command(void *session, const void *command, size_t command_size,
                            const void *out, size_t out_size);
char *arkex_ic_close(void *session);
int arkex_ic_is_open(void *session);
// Main-thread run loop for standalone callers.
void arkex_ic_run_loop(void);
void arkex_ic_stop_loop(void);
#endif
