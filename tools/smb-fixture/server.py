"""Serve disposable SMB2 shares on loopback; fault injection is explicitly opt-in."""

import argparse
import json
import logging
from pathlib import Path

from impacket import smb3structs as smb2
from impacket.nt_errors import (
    STATUS_ACCESS_DENIED,
    STATUS_END_OF_FILE,
    STATUS_NETWORK_NAME_DELETED,
    STATUS_SUCCESS,
)
from impacket.ntlm import compute_lmhash, compute_nthash
from impacket.smbserver import SimpleSMBServer

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("root", type=Path)
parser.add_argument("--faults", action="store_true")
args = parser.parse_args()
logging.getLogger().setLevel(logging.CRITICAL)
root = args.root.resolve()
server = SimpleSMBServer(listenAddress="127.0.0.1", listenPort=0)
server.setSMB2Support(True)
for name, directory, readonly in [
    ("ArkeX", "one", "no"),
    ("Other", "two", "no"),
    ("ReadOnly", "three", "yes"),
]:
    path = root / directory
    path.mkdir()
    server.addShare(name, str(path), readOnly=readonly)
server.addCredential("u", 0, compute_lmhash("p"), compute_nthash("p"))
service = server.getServer()
invalid_trees = set()
expired_paths = set()


def opened_path(conn_id, request):
    connection = service.getConnectionData(conn_id)
    file_id = request["FileID"].getData()
    if file_id == b"\xff" * 16 and "SMB2_CREATE" in connection["LastRequest"]:
        file_id = connection["LastRequest"]["SMB2_CREATE"]["FileID"]
    return Path(connection["OpenedFiles"].get(file_id, {}).get("FileName", ""))


def expire_once(conn_id, packet, path):
    if path in expired_paths:
        return False
    expired_paths.add(path)
    invalid_trees.add((conn_id, packet["TreeID"]))
    return True


def create(conn_id, service, packet):
    if (conn_id, packet["TreeID"]) in invalid_trees:
        return [smb2.SMB2Error()], None, STATUS_NETWORK_NAME_DELETED
    shares = service.getConnectionData(conn_id)["ConnectedShares"]
    share = shares.get(packet["TreeID"], {})
    request = smb2.SMB2Create(packet["Data"])
    writes = (
        smb2.FILE_WRITE_DATA | smb2.FILE_APPEND_DATA | smb2.FILE_WRITE_EA
        | smb2.FILE_WRITE_ATTRIBUTES | smb2.DELETE | smb2.GENERIC_WRITE
        | smb2.GENERIC_ALL
    )
    # SimpleSMBServer records readOnly but does not enforce it in SMB2 CREATE.
    if share.get("shareName", "").upper() == "READONLY" and (
        request["DesiredAccess"] & writes
        or request["CreateDisposition"] != smb2.FILE_OPEN
    ):
        return [smb2.SMB2Error()], None, STATUS_ACCESS_DENIED
    return original_create(conn_id, service, packet)


def query_directory(conn_id, service, packet):
    request = smb2.SMB2QueryDirectory(packet["Data"])
    path = opened_path(conn_id, request)
    if (conn_id, packet["TreeID"]) in invalid_trees or (
        path.name == "stale-listing" and expire_once(conn_id, packet, path)
    ):
        return [smb2.SMB2Error()], None, STATUS_NETWORK_NAME_DELETED
    return original_query(conn_id, service, packet)


def read(conn_id, service, packet):
    request = smb2.SMB2Read(packet["Data"])
    path = opened_path(conn_id, request)
    if (conn_id, packet["TreeID"]) in invalid_trees or (
        path.name in ("stale-read-head.bin", "stale-download.bin")
        and expire_once(conn_id, packet, path)
    ):
        return [smb2.SMB2Error()], None, STATUS_NETWORK_NAME_DELETED
    if path.name == "early-eof.bin" and request["Offset"] >= 256 * 1024:
        return [smb2.SMB2Error()], None, STATUS_END_OF_FILE
    return original_read(conn_id, service, packet)


def write(conn_id, service, packet):
    path = opened_path(conn_id, smb2.SMB2Write(packet["Data"]))
    if (conn_id, packet["TreeID"]) in invalid_trees or (
        path.name == "stale-upload.bin" and expire_once(conn_id, packet, path)
    ):
        return [smb2.SMB2Error()], None, STATUS_NETWORK_NAME_DELETED
    return original_write(conn_id, service, packet)


def set_info(conn_id, service, packet):
    if (conn_id, packet["TreeID"]) in invalid_trees:
        return [smb2.SMB2Error()], None, STATUS_NETWORK_NAME_DELETED
    request = smb2.SMB2SetInfo(packet["Data"])
    path = opened_path(conn_id, request)
    result = original_set_info(conn_id, service, packet)
    if (
        request["FileInfoClass"] == smb2.SMB2_FILE_RENAME_INFO
        and path.name == "rename-lost-reply.txt"
        and result[2] == STATUS_SUCCESS
        and expire_once(conn_id, packet, path)
    ):
        return [smb2.SMB2Error()], None, STATUS_NETWORK_NAME_DELETED
    return result


original_create = service.hookSmb2Command(smb2.SMB2_CREATE, create)
if args.faults:
    original_query = service.hookSmb2Command(smb2.SMB2_QUERY_DIRECTORY, query_directory)
    original_read = service.hookSmb2Command(smb2.SMB2_READ, read)
    original_write = service.hookSmb2Command(smb2.SMB2_WRITE, write)
    original_set_info = service.hookSmb2Command(smb2.SMB2_SET_INFO, set_info)
print(json.dumps({"port": service.server_address[1]}), flush=True)
server.start()
