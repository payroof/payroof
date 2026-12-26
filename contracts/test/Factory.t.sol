// SPDX-License-Identifier: MIT OR Apache-2.0
pragma solidity 0.9.0;

import {Deposit} from "../src/Deposit.sol";
import {DepositFactory} from "../src/DepositFactory.sol";
import {ReentrantMerchant, Receiver, Token, Vm} from "./Mocks.sol";

contract FactoryTest {
    Vm private constant VM = Vm(address(uint160(uint256(keccak256("hevm cheat code")))));
    address private constant NATIVE = address(0);
    address private constant MERCHANT = address(0xA11CE);
    bytes32 private constant NAMESPACE = keccak256("shop");
    uint256 private constant BPS = 100;

    DepositFactory private factory;
    Receiver private feeRecipient;
    Token private token;

    function setUp() public {
        factory = new DepositFactory();
        feeRecipient = new Receiver();
        token = new Token(Token.Kind.Standard);
    }

    // ---- helpers

    function _terms(uint256 bps) private view returns (DepositFactory.Terms memory) {
        return DepositFactory.Terms(MERCHANT, bps == 0 ? address(0) : address(feeRecipient), bps);
    }

    function _one(uint256 index) private pure returns (uint256[] memory indexes) {
        indexes = new uint256[](1);
        indexes[0] = index;
    }

    function _sweep(uint256 bps, address asset, uint256[] memory indexes)
        private
        returns (DepositFactory.Result[] memory results, uint256 received)
    {
        VM.prank(MERCHANT);
        return factory.sweep(_terms(bps), NAMESPACE, asset, indexes);
    }

    function _deposit(uint256 bps, uint256 index) private view returns (address payable) {
        return payable(factory.depositAddress(_terms(bps), NAMESPACE, index));
    }

    function _pay(address to, uint256 amount) private {
        VM.deal(address(this), amount);
        // A nonzero CALL value adds the 2300 gas stipend to the gas argument.
        (bool ok,) = to.call{value: amount, gas: 0}("");
        assert(ok);
    }

    function _is(DepositFactory.Status a, DepositFactory.Status b) private pure {
        require(uint256(a) == uint256(b), "status");
    }

    function _eq(uint256 a, uint256 b, string memory what) private pure {
        require(a == b, what);
    }

    // ---- addresses

    function testAddressCommitsToEveryTerm() public view {
        address base = _deposit(BPS, 7);
        DepositFactory.Terms memory terms = _terms(BPS);
        require(base != factory.depositAddress(terms, NAMESPACE, 8), "index");
        require(base != factory.depositAddress(terms, keccak256("other"), 7), "namespace");
        terms.merchant = address(0xBAD);
        require(base != factory.depositAddress(terms, NAMESPACE, 7), "merchant");
        terms = _terms(BPS);
        terms.feeRecipient = address(0xBAD);
        require(base != factory.depositAddress(terms, NAMESPACE, 7), "fee recipient");
        require(base != factory.depositAddress(_terms(BPS + 1), NAMESPACE, 7), "rate");
    }

    function testFuzzInitCodeUsesFullConstructorWords(address merchant, address recipient, uint16 rate) public view {
        VM.assume(merchant != address(0) && recipient != address(0));
        uint256 bps = uint256(rate) % 501;
        if (bps == 0) recipient = address(0);
        DepositFactory.Terms memory terms = DepositFactory.Terms(merchant, recipient, bps);
        bytes32 expected = keccak256(bytes.concat(type(Deposit).creationCode, abi.encode(merchant, recipient, bps)));
        require(factory.initCodeHash(terms) == expected, "constructor encoding");
    }

    // ---- sweeping

    function testAcceptsPlainPaymentsBeforeAndAfterTheFirstSweepAndSweepsAgain() public {
        address deposit = _deposit(BPS, 1);
        for (uint256 round = 1; round <= 3; ++round) {
            _pay(deposit, 1 ether);
            (DepositFactory.Result[] memory results, uint256 received) = _sweep(BPS, NATIVE, _one(1));
            _is(results[0].status, DepositFactory.Status.Swept);
            _eq(received, 0.99 ether, "received");
            _eq(MERCHANT.balance, 0.99 ether * round, "merchant");
            _eq(address(feeRecipient).balance, 0.01 ether * round, "fee");
            require(deposit.code.length != 0, "stays deployed");
        }
    }

    function testEmptyAddressesAreNeitherDeployedNorFailed() public {
        (DepositFactory.Result[] memory results, uint256 received) = _sweep(BPS, NATIVE, _one(1));
        _is(results[0].status, DepositFactory.Status.Empty);
        _eq(received, 0, "received");
        require(_deposit(BPS, 1).code.length == 0, "deployed");
    }

    function testOnlyTheMerchantSweepsAndOnlyThroughTheFactory() public {
        address payable deposit = _deposit(BPS, 1);
        _pay(deposit, 1 ether);
        (bool ok,) = address(factory).call(abi.encodeCall(factory.sweep, (_terms(BPS), NAMESPACE, NATIVE, _one(1))));
        require(!ok, "a stranger swept");
        // Naming oneself as the merchant leads to another address.
        DepositFactory.Terms memory forged = _terms(BPS);
        forged.merchant = address(this);
        (DepositFactory.Result[] memory results,) = factory.sweep(forged, NAMESPACE, NATIVE, _one(1));
        _is(results[0].status, DepositFactory.Status.Empty);
        _eq(deposit.balance, 1 ether, "untouched");
        _sweep(BPS, NATIVE, _one(1));
        VM.prank(MERCHANT);
        (ok,) = deposit.call(abi.encodeCall(Deposit.sweep, (NATIVE)));
        require(!ok, "even the merchant needs the factory");
        VM.prank(address(feeRecipient));
        (ok,) = deposit.call(abi.encodeCall(Deposit.claimFee, (NATIVE)));
        require(!ok, "and the fee recipient");
    }

    function testInvalidTermsCannotBeDeployed() public {
        DepositFactory.Terms[4] memory invalid = [
            DepositFactory.Terms(address(0), address(0), 0),
            DepositFactory.Terms(MERCHANT, address(feeRecipient), 501),
            DepositFactory.Terms(MERCHANT, address(feeRecipient), 0),
            DepositFactory.Terms(MERCHANT, address(0), 1)
        ];
        for (uint256 i; i < invalid.length; ++i) {
            DepositFactory.Terms memory terms = invalid[i];
            VM.expectRevert(Deposit.InvalidTerms.selector);
            new Deposit(terms.merchant, terms.feeRecipient, terms.feeBps);
            VM.expectRevert(Deposit.InvalidTerms.selector);
            factory.depositAddress(terms, NAMESPACE, 1);
            VM.expectRevert(Deposit.InvalidTerms.selector);
            factory.initCodeHash(terms);
            if (terms.merchant == address(0)) continue;
            VM.prank(MERCHANT);
            VM.expectRevert(Deposit.InvalidTerms.selector);
            factory.sweep(terms, NAMESPACE, NATIVE, _one(1));
        }
    }

    function testRefusedNativeFeeIsDeferredAndClaimedOnce() public {
        Receiver.Mood[3] memory moods = [Receiver.Mood.Refuse, Receiver.Mood.BurnGas, Receiver.Mood.HugeReturn];
        for (uint256 i; i < moods.length; ++i) {
            address payable deposit = _deposit(BPS, i);
            feeRecipient.setMood(moods[i]);
            uint256 before = address(feeRecipient).balance;
            _pay(deposit, 1 ether);
            (DepositFactory.Result[] memory results, uint256 received) = _sweep(BPS, NATIVE, _one(i));
            _is(results[0].status, DepositFactory.Status.FeeDeferred);
            _eq(received, 0.99 ether, "the merchant is paid regardless");
            _eq(Deposit(deposit).deferredFee(NATIVE), 0.01 ether, "deferred");
            // A second sweep neither takes nor charges the deferred fee.
            (results, received) = _sweep(BPS, NATIVE, _one(i));
            _is(results[0].status, DepositFactory.Status.Empty);
            _eq(received, 0, "nothing left for the merchant");
            feeRecipient.setMood(Receiver.Mood.Accept);
            VM.prank(address(feeRecipient));
            _eq(factory.claimFees(_terms(BPS), NAMESPACE, NATIVE, _one(i)), 0.01 ether, "claimed");
            VM.prank(address(feeRecipient));
            _eq(factory.claimFees(_terms(BPS), NAMESPACE, NATIVE, _one(i)), 0, "claimed twice");
            _eq(address(feeRecipient).balance, before + 0.01 ether, "paid once");
        }
    }

    function testOnlyTheFeeRecipientClaims() public {
        VM.prank(MERCHANT);
        (bool ok,) = address(factory).call(abi.encodeCall(factory.claimFees, (_terms(BPS), NAMESPACE, NATIVE, _one(1))));
        require(!ok, "the merchant claimed the fee");
    }

    function testOneFailingAddressDoesNotUndoTheOthers() public {
        // The factory's own code at one deposit address refuses `sweep(address)`.
        uint256[] memory indexes = new uint256[](3);
        for (uint256 i; i < 3; ++i) {
            indexes[i] = i;
            token.mint(_deposit(BPS, i), 1000);
        }
        VM.etch(_deposit(BPS, 1), address(factory).code);
        (DepositFactory.Result[] memory results, uint256 received) = _sweep(BPS, address(token), indexes);
        _is(results[0].status, DepositFactory.Status.Swept);
        _is(results[1].status, DepositFactory.Status.Failed);
        _is(results[2].status, DepositFactory.Status.Swept);
        _eq(received, 1980, "received");
    }

    function testTokenVariants() public {
        for (uint256 kind; kind < 4; ++kind) {
            Token variant = new Token(Token.Kind(kind));
            uint256 before = variant.balanceOf(MERCHANT);
            variant.mint(_deposit(BPS, 1), 10_000);
            (DepositFactory.Result[] memory results, uint256 received) = _sweep(BPS, address(variant), _one(1));
            _is(results[0].status, DepositFactory.Status.Swept);
            _eq(results[0].net, 9900, "net");
            // `received` tells the truth about a token that charges for transfers.
            _eq(received, Token.Kind(kind) == Token.Kind.TransferFee ? 9801 : 9900, "received");
            _eq(variant.balanceOf(MERCHANT) - before, received, "balance");
            // The fee recipient is blocked by the issuer: deferred, the merchant is still paid.
            variant.setBlocked(address(feeRecipient), true);
            variant.mint(_deposit(BPS, 1), 10_000);
            (results,) = _sweep(BPS, address(variant), _one(1));
            _is(results[0].status, DepositFactory.Status.FeeDeferred);
            // The merchant is blocked: this address fails and keeps its money.
            variant.setBlocked(MERCHANT, true);
            variant.mint(_deposit(BPS, 1), 10_000);
            (results,) = _sweep(BPS, address(variant), _one(1));
            _is(results[0].status, DepositFactory.Status.Failed);
            _eq(Deposit(_deposit(BPS, 1)).available(address(variant)), 10_000, "kept");
            _eq(Deposit(_deposit(BPS, 1)).deferredFee(address(variant)), 100, "no fee without a payout");
        }
    }

    function testReentrancyGainsNothing() public {
        ReentrantMerchant merchant = new ReentrantMerchant(factory);
        DepositFactory.Terms memory terms = DepositFactory.Terms(address(merchant), address(feeRecipient), BPS);
        uint256[] memory indexes = new uint256[](2);
        indexes[1] = 1;
        feeRecipient.setMood(Receiver.Mood.Refuse);
        for (uint256 i; i < 2; ++i) {
            _pay(factory.depositAddress(terms, NAMESPACE, i), 1 ether);
        }
        (DepositFactory.Result[] memory results, uint256 received) =
            merchant.sweep(address(feeRecipient), BPS, NAMESPACE, indexes);
        _eq(merchant.reentries(), 2, "both nested batches rejected");
        _eq(received, results[0].net + results[1].net, "one balance delta per batch");
        _eq(address(merchant).balance, 1.98 ether, "exactly the net");
        for (uint256 i; i < 2; ++i) {
            address deposit = factory.depositAddress(terms, NAMESPACE, i);
            _eq(deposit.balance, 0.01 ether, "the fee is still there");
            _eq(Deposit(payable(deposit)).deferredFee(NATIVE), 0.01 ether, "and owed");
        }
    }

    function testFuzzSplit(uint96 amount, uint16 rate) public {
        uint256 bps = uint256(rate) % 501;
        VM.assume(amount != 0);
        token.mint(_deposit(bps, 3), amount);
        (DepositFactory.Result[] memory results, uint256 received) = _sweep(bps, address(token), _one(3));
        _eq(results[0].fee, uint256(amount) * bps / 10_000, "rounds down");
        _eq(results[0].net + results[0].fee, amount, "nothing lost");
        _eq(received, results[0].net, "received");
    }
}
