// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.8.39;

import {Deposit} from "../src/Deposit.sol";
import {DepositFactory} from "../src/DepositFactory.sol";
import {Deploy} from "./Deploy.s.sol";

interface VmFiles {
    function etch(address target, bytes calldata code) external;
    function writeFile(string calldata path, string calldata data) external;
    function toString(bytes calldata value) external pure returns (string memory);
    function toString(bytes32 value) external pure returns (string memory);
    function toString(address value) external pure returns (string memory);
    function toString(uint256 value) external pure returns (string memory);
}

/// Writes the files other implementations are checked against: `forge script script/Vectors.s.sol`.
contract Vectors {
    bool public constant IS_SCRIPT = true;
    VmFiles private constant VM = VmFiles(address(uint160(uint256(keccak256("hevm cheat code")))));
    /// Any fixed address will do: it only has to be the same every time.
    DepositFactory private constant FACTORY = DepositFactory(address(0xFAC7));

    function run() external {
        VM.writeFile("vectors.json", vectors());
        VM.writeFile("deposit.creation.hex", creationCode());
        VM.writeFile("factory.creation.hex", factoryCreationCode());
        VM.writeFile("factory.runtime.hex", factoryRuntimeCode());
    }

    function factoryRuntimeCode() public pure returns (string memory) {
        return string.concat(VM.toString(type(DepositFactory).runtimeCode), "\n");
    }

    function factoryCreationCode() public pure returns (string memory) {
        return string.concat(VM.toString(type(DepositFactory).creationCode), "\n");
    }

    function creationCode() public pure returns (string memory) {
        return string.concat(VM.toString(type(Deposit).creationCode), "\n");
    }

    function vectors() public returns (string memory json) {
        VM.etch(address(FACTORY), address(new DepositFactory()).code);
        json = string.concat(
            '{"deployed_factory":"',
            VM.toString(new Deploy().factoryAddress()),
            '","factory_runtime_hash":"',
            VM.toString(keccak256(type(DepositFactory).runtimeCode)),
            '","factory":"',
            VM.toString(address(FACTORY)),
            '","deposit_code_hash":"',
            VM.toString(FACTORY.DEPOSIT_CODE_HASH()),
            '","vectors":[\n'
        );
        uint256[4] memory indexes = [uint256(0), 1, 17, 2 ** 31 - 1];
        for (uint256 i; i < 8; ++i) {
            // Every other vector has no fee.
            uint256 bps = i % 2 == 0 ? 0 : 50 * i;
            DepositFactory.Terms memory terms =
                DepositFactory.Terms(_address("merchant", i), bps == 0 ? address(0) : _address("fee", i), bps);
            json = string.concat(
                json, i == 0 ? "" : ",\n", _vector(terms, keccak256(abi.encode("namespace", i)), indexes[i % 4])
            );
        }
        json = string.concat(json, "\n]}\n");
    }

    function _address(string memory label, uint256 i) private pure returns (address) {
        return address(uint160(uint256(keccak256(abi.encode(label, i)))));
    }

    function _vector(DepositFactory.Terms memory terms, bytes32 namespace, uint256 index)
        private
        view
        returns (string memory)
    {
        string memory input = string.concat(
            '{"merchant":"',
            VM.toString(terms.merchant),
            '","fee_recipient":"',
            VM.toString(terms.feeRecipient),
            '","fee_bps":',
            VM.toString(terms.feeBps),
            ',"namespace":"',
            VM.toString(namespace),
            '","index":',
            VM.toString(index)
        );
        return string.concat(
            input,
            ',"salt":"',
            VM.toString(FACTORY.salt(namespace, index)),
            '","init_code_hash":"',
            VM.toString(FACTORY.initCodeHash(terms)),
            '","address":"',
            VM.toString(FACTORY.depositAddress(terms, namespace, index)),
            '"}'
        );
    }
}
